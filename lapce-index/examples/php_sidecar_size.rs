//! cargo run --release -p lapce-index --example php_sidecar_size -- /path/to/laravel/project
//! Read-only size count for the PHP symbol sidecar. Writes nothing, builds no index.
//! Mirrors Engine's file selection (project walk + Composer autoload roots, vendor
//! included) and tallies symbols by kind, vendor vs project, and serialised bytes.
//! UNCOMPILED proposal: run `cargo check -p lapce-index --examples` first.
use ignore::WalkBuilder;
use lapce_index::php::{
    composer::Composer,
    scanner::{self, Kind},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

#[derive(Default)]
struct Tally {
    files: usize,
    non_php_files: usize,
    symbols: BTreeMap<String, usize>,
    bytes_all: usize,
    bytes_trimmed: usize,
    symbols_trimmed: usize,
    path_bytes: usize,
}

fn blocked(path: &Path) -> bool {
    path.components().any(|p| {
        matches!(
            p.as_os_str().to_str(),
            Some(".git" | "node_modules" | "target" | ".idea" | ".cache")
        )
    })
}

// Same predicate as the proposed vendor trim: imports, attributes, private members.
fn trimmed_away(s: &scanner::Symbol) -> bool {
    matches!(s.kind, Kind::Import | Kind::Attribute) || s.kind.index_only()
        || (matches!(s.kind, Kind::Method | Kind::Property | Kind::Constant)
            && s.visibility.as_deref() == Some("private"))
}

fn main() {
    let root = PathBuf::from(
        std::env::args().nth(1).expect("usage: php_sidecar_size <project>"),
    )
    .canonicalize()
    .expect("project path");
    let composer = Composer::load(&root);
    let vendor = composer.vendor.canonicalize().unwrap_or(composer.vendor.clone());
    let cancel = AtomicBool::new(false);
    let mut roots = vec![(root.clone(), false)];
    roots.extend(
        composer
            .roots
            .iter()
            .chain(composer.files.iter())
            .map(|p| (p.clone(), p.starts_with(&composer.vendor))),
    );
    let mut paths = BTreeSet::new();
    for (base, explicit) in roots {
        let base = base.canonicalize().unwrap_or(base);
        let mut builder = WalkBuilder::new(&base);
        builder.require_git(false).follow_links(false);
        if explicit {
            builder.git_ignore(false).git_exclude(false).git_global(false);
        }
        builder.filter_entry(|e| !blocked(e.path()));
        for entry in builder.build().flatten() {
            if entry.file_type().is_some_and(|f| f.is_file())
                && !composer.excluded(entry.path())
            {
                if let Ok(path) = entry.path().canonicalize() {
                    if path.starts_with(&root) {
                        paths.insert(path);
                    }
                }
            }
        }
    }
    let mut project = Tally::default();
    let mut vendor_t = Tally::default();
    let mut biggest: Vec<(usize, PathBuf)> = Vec::new();
    for path in &paths {
        let is_vendor = !vendor.as_os_str().is_empty() && path.starts_with(&vendor);
        let tally = if is_vendor { &mut vendor_t } else { &mut project };
        tally.files += 1;
        tally.path_bytes += path.as_os_str().len();
        let Ok(bytes) = std::fs::read(path) else { continue };
        if bytes.len() > 1_048_576 || bytes.contains(&0) {
            continue;
        }
        let Ok(source) = String::from_utf8(bytes) else { continue };
        if path.extension().is_none_or(|e| e != "php") {
            tally.non_php_files += 1;
            continue;
        }
        let Ok(found) = scanner::scan_laravel(&source, &cancel, composer.laravel) else {
            continue;
        };
        let mut file_bytes = 0;
        for symbol in &found.symbols {
            let size = serde_json::to_vec(symbol).map(|b| b.len() + 1).unwrap_or(0);
            *tally.symbols.entry(format!("{:?}", symbol.kind)).or_default() += 1;
            tally.bytes_all += size;
            file_bytes += size;
            if !trimmed_away(symbol) {
                tally.bytes_trimmed += size;
                tally.symbols_trimmed += 1;
            }
        }
        biggest.push((file_bytes, path.clone()));
    }
    // Per-file cache row: path key + size + u128 mtime + 64-hex hash + empty symbols wrapper.
    const ROW_OVERHEAD: usize = 130;
    let report = |name: &str, t: &Tally| {
        let symbols: usize = t.symbols.values().sum();
        let rows = t.path_bytes + t.files * ROW_OVERHEAD;
        println!("{name}: files={} (non-php text {}) symbols={symbols} by kind {:?}", t.files, t.non_php_files, t.symbols);
        println!(
            "  bytes: symbols={} ({:.1} MiB) file rows~={} ({:.1} MiB) total~={:.1} MiB",
            t.bytes_all, t.bytes_all as f64 / 1048576.0,
            rows, rows as f64 / 1048576.0,
            (t.bytes_all + rows) as f64 / 1048576.0
        );
        if name == "vendor" {
            println!(
                "  after vendor trim (imports, attributes, private members dropped): symbols={} bytes={} ({:.1} MiB) total~={:.1} MiB",
                t.symbols_trimmed, t.bytes_trimmed, t.bytes_trimmed as f64 / 1048576.0,
                (t.bytes_trimmed + rows) as f64 / 1048576.0
            );
        }
    };
    println!("root={} vendor={}", root.display(), vendor.display());
    report("project", &project);
    report("vendor", &vendor_t);
    let before = (project.bytes_all + project.path_bytes + project.files * ROW_OVERHEAD)
        + (vendor_t.bytes_all + vendor_t.path_bytes + vendor_t.files * ROW_OVERHEAD);
    let after = (project.bytes_all + project.path_bytes + project.files * ROW_OVERHEAD)
        + (vendor_t.bytes_trimmed + vendor_t.path_bytes + vendor_t.files * ROW_OVERHEAD);
    println!(
        "estimated sidecar: current format {:.1} MiB, with vendor trim {:.1} MiB, cap 64 MiB",
        before as f64 / 1048576.0,
        after as f64 / 1048576.0
    );
    println!("(symbol bytes use this build's serde shape: run once on main for the old shape and once on the patch for the slim shape)");
    biggest.sort_by(|a, b| b.0.cmp(&a.0));
    for (bytes, path) in biggest.iter().take(10) {
        println!("  top file {bytes} B {}", path.display());
    }
}
