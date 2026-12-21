//! Pakem Blade Static Analyzer — Canonical Path Guard & 3-Color DFS (Core 3)
//!
//! Memindahkan verifikasi struktural template (`@include`, `@extends`, duplikasi `@section`,
//! siklus rekursi, dan kontrak komponen) dari hot-path HTTP request ke fase `Analyze`
//! yang deterministik, bebas I/O di request time, dan aman terhadap path traversal.

use crate::arena::{ArenaLimits, ArenaTemplate, NodeKind as ArenaNodeKind, parse_arena};
use crate::ast::{Node, TemplateAst};
use crate::diagnostic::{Diagnostic, DiagnosticBag, FileId, SourceSpan, SourceTable};
use crate::parser::parse;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// Batas ukuran file template bawaan (1 MiB).
pub const DEFAULT_MAX_FILE_BYTES: u64 = 1024 * 1024;
/// Batas kedalaman include/extends bawaan untuk mencegah stack overflow.
pub const DEFAULT_MAX_DEPTH: usize = 32;
/// Batas jumlah file maksimum yang di-scan otomatis dalam satu direktori.
pub const DEFAULT_MAX_FILES: usize = 2048;

const TEMPLATE_EXTENSIONS: [&str; 4] = [".blade.rs", ".blade", ".blade.php", ".html"];

/// Penjaga path kanonik untuk mencegah path traversal (`../`, null byte, symlink keluar root)
/// sekaligus menormalisasi `./partials/nav`, `partials/nav`, dan `partials.nav` ke `FileId` yang sama.
#[derive(Debug, Clone)]
pub struct SafeIncludeRoot {
    root: PathBuf,
}

impl SafeIncludeRoot {
    /// Bangun [`SafeIncludeRoot`] dengan mengkanonikalisasi `root_dir` satu kali.
    pub fn new(root_dir: impl AsRef<Path>) -> Result<Self, Diagnostic> {
        let raw = root_dir.as_ref();
        let canonical = fs::canonicalize(raw).map_err(|e| {
            Diagnostic::error(
                "BLADE-E002",
                format!("Direktori root template tidak ditemukan '{}': {}", raw.display(), e),
            )
        })?;
        Ok(Self { root: canonical })
    }

    /// Kembalikan path root yang sudah dikanonikalisasi.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Resolusi nama logis template (`partials.nav`, `./partials/nav`, `layouts/app.blade.rs`)
    /// menjadi `(canonical_path, normalized_relative_key)`.
    pub fn resolve(
        &self,
        logical_name: &str,
        max_file_bytes: u64,
    ) -> Result<(PathBuf, Arc<str>), Diagnostic> {
        self.resolve_with_extensions(logical_name, &TEMPLATE_EXTENSIONS, max_file_bytes)
    }

    /// Resolusi nama logis file terhadap daftar ekstensi yang diizinkan (dipakai oleh Blade maupun `pakem::flow`).
    pub fn resolve_with_extensions(
        &self,
        logical_name: &str,
        extensions: &[&str],
        max_file_bytes: u64,
    ) -> Result<(PathBuf, Arc<str>), Diagnostic> {
        let trimmed = logical_name.trim();
        if trimmed.is_empty() || trimmed.contains('\0') {
            return Err(Diagnostic::error(
                "BLADE-E003",
                format!("Path template tidak valid (kosong atau mengandung null byte): {:?}", logical_name),
            ));
        }

        if trimmed.starts_with('/') || trimmed.starts_with('\\') {
            return Err(Diagnostic::error(
                "BLADE-E003",
                format!("Path template absolut ditolak di luar root: '{}'", trimmed),
            ));
        }

        // Cek komponen path mentah sebelum normalisasi dot-notation.
        for comp in Path::new(trimmed).components() {
            match comp {
                Component::Prefix(_) | Component::RootDir | Component::ParentDir => {
                    return Err(Diagnostic::error(
                        "BLADE-E003",
                        format!("Path traversal atau prefix drive ditolak: '{}'", trimmed),
                    ));
                }
                Component::CurDir | Component::Normal(_) => {}
            }
        }

        let has_known_ext = extensions.iter().any(|ext| trimmed.ends_with(ext));
        let has_sep = trimmed.contains('/') || trimmed.contains('\\');

        let rel_base = if !has_sep && !has_known_ext {
            trimmed.replace('.', "/")
        } else {
            trimmed.replace('\\', "/")
        };

        let mut clean_rel = PathBuf::new();
        for comp in Path::new(&rel_base).components() {
            match comp {
                Component::CurDir => {}
                Component::Normal(seg) => clean_rel.push(seg),
                Component::Prefix(_) | Component::RootDir | Component::ParentDir => {
                    return Err(Diagnostic::error(
                        "BLADE-E003",
                        format!("Path keluar dari root template: '{}'", trimmed),
                    ));
                }
            }
        }

        if clean_rel.as_os_str().is_empty() {
            return Err(Diagnostic::error(
                "BLADE-E003",
                format!("Path template tidak valid: '{}'", trimmed),
            ));
        }

        let candidates: Vec<PathBuf> = if has_known_ext || extensions.is_empty() {
            vec![self.root.join(&clean_rel)]
        } else {
            let base_str = clean_rel.to_string_lossy();
            extensions
                .iter()
                .map(|ext| self.root.join(format!("{base_str}{ext}")))
                .collect()
        };

        let mut resolved_canonical: Option<PathBuf> = None;

        for cand in &candidates {
            match fs::canonicalize(cand) {
                Ok(c) => {
                    resolved_canonical = Some(c);
                    break;
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(Diagnostic::error(
                        "BLADE-E002",
                        format!("Gagal mengakses template '{}': {}", trimmed, e),
                    ));
                }
            }
        }

        let canonical = match resolved_canonical {
            Some(c) => c,
            None => {
                return Err(Diagnostic::error(
                    "BLADE-E002",
                    format!("Target template '{}' tidak ditemukan", trimmed),
                ));
            }
        };

        if !canonical.starts_with(&self.root) {
            return Err(Diagnostic::error(
                "BLADE-E003",
                format!(
                    "Path '{}' keluar dari root template '{}'",
                    trimmed,
                    self.root.display()
                ),
            ));
        }

        let meta = fs::metadata(&canonical).map_err(|e| {
            Diagnostic::error(
                "BLADE-E002",
                format!("Gagal membaca metadata template '{}': {}", trimmed, e),
            )
        })?;

        if meta.len() > max_file_bytes {
            return Err(Diagnostic::error(
                "BLADE-E004",
                format!(
                    "Ukuran template '{}' ({} bytes) melebihi batas maksimum {} bytes",
                    trimmed,
                    meta.len(),
                    max_file_bytes
                ),
            ));
        }

        let rel = canonical.strip_prefix(&self.root).map_err(|_| {
            Diagnostic::error(
                "BLADE-E003",
                format!("Path '{}' gagal dinormalisasi terhadap root", trimmed),
            )
        })?;

        let display_key = rel.to_string_lossy().replace('\\', "/");
        Ok((canonical, Arc::<str>::from(display_key)))
    }
}

/// Status node dalam 3-color DFS untuk deteksi siklus tanpa false-positive pada diamond include.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisitColor {
    Unvisited,
    Visiting,
    Visited,
}

/// Konfigurasi static analyzer untuk template Blade.
#[derive(Debug, Clone, Copy)]
pub struct AnalyzerConfig {
    pub max_depth: usize,
    pub max_files: usize,
    pub max_file_bytes: u64,
    pub strict_slots: bool,
}

impl Default for AnalyzerConfig {
    fn default() -> Self {
        Self {
            max_depth: DEFAULT_MAX_DEPTH,
            max_files: DEFAULT_MAX_FILES,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            strict_slots: true,
        }
    }
}

/// Hook kontrak komponen agar Step 4 (Arena AST + Component Slots) dapat memverifikasi
/// `<x-component>` dan `<x-slot:...>` pada fase Analyze.
pub trait ComponentContract {
    fn check_component(
        &self,
        name: &str,
        raw_attrs: &str,
        slot_names: &[&str],
        span: Option<SourceSpan>,
        strict_slots: bool,
        bag: &mut DiagnosticBag,
    );
}

/// Metadata komponen Blade yang ditemukan di bawah `components/` selama analisis statis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredComponent {
    pub name: String,
    pub file_key: String,
    pub props: Vec<(String, bool)>,
    pub slots: Vec<String>,
}

/// Hasil analisis statis direktori template.
#[derive(Debug)]
pub struct AnalysisResult {
    pub table: SourceTable,
    pub diagnostics: DiagnosticBag,
    pub files_analyzed: usize,
    pub components: Vec<DiscoveredComponent>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EdgeKind {
    Required,
    OptionalIf,
}

struct IncludeEdge {
    target: String,
    kind: EdgeKind,
    start: usize,
    end: usize,
}

#[derive(Default)]
struct ComponentMeta {
    slots: HashSet<String>,
    props: Vec<(String, bool)>,
}

struct ComponentCallSite {
    comp_name: String,
    target_logical: String,
    passed_props: HashSet<String>,
    passed_slots: Vec<(String, usize, usize)>,
    start: usize,
    end: usize,
}

/// Analisis seluruh template di `root_dir` dengan konfigurasi bawaan.
pub fn analyze_dir(root_dir: impl AsRef<Path>) -> AnalysisResult {
    analyze_dir_with_config(root_dir, AnalyzerConfig::default(), None)
}

/// Analisis seluruh template di `root_dir` dengan [`AnalyzerConfig`] dan hook [`ComponentContract`] opsional.
pub fn analyze_dir_with_config(
    root_dir: impl AsRef<Path>,
    config: AnalyzerConfig,
    contract: Option<&dyn ComponentContract>,
) -> AnalysisResult {
    let mut table = SourceTable::new();
    let mut diagnostics = DiagnosticBag::new();

    let safe_root = match SafeIncludeRoot::new(root_dir) {
        Ok(r) => r,
        Err(diag) => {
            diagnostics.push(diag);
            return AnalysisResult {
                table,
                diagnostics,
                files_analyzed: 0,
                components: Vec::new(),
            };
        }
    };

    let mut discovered_files = Vec::new();
    collect_template_paths(
        safe_root.root(),
        config.max_files,
        &mut discovered_files,
        &mut diagnostics,
    );
    discovered_files.sort();

    let mut id_to_path: HashMap<FileId, PathBuf> = HashMap::new();
    let mut entry_ids: Vec<FileId> = Vec::with_capacity(discovered_files.len());

    for abs_path in discovered_files {
        let Ok(canonical) = fs::canonicalize(&abs_path) else {
            continue;
        };
        if !canonical.starts_with(safe_root.root()) {
            diagnostics.push(Diagnostic::error(
                "BLADE-E003",
                format!(
                    "Symlink atau file '{}' keluar dari root template",
                    abs_path.display()
                ),
            ));
            continue;
        }
        let Ok(rel) = canonical.strip_prefix(safe_root.root()) else {
            continue;
        };
        let key: Arc<str> = Arc::from(rel.to_string_lossy().replace('\\', "/"));
        match table.intern(key) {
            Ok(fid) => {
                id_to_path.insert(fid, canonical);
                entry_ids.push(fid);
            }
            Err(e) => {
                diagnostics.push(Diagnostic::error("BLADE-E004", e.to_string()));
                break;
            }
        }
    }

    let mut colors: HashMap<FileId, VisitColor> = HashMap::new();
    let mut stack: Vec<FileId> = Vec::new();
    let mut component_meta: HashMap<FileId, ComponentMeta> = HashMap::new();
    let mut files_analyzed = 0usize;

    for fid in entry_ids {
        if matches!(colors.get(&fid), Some(VisitColor::Visited)) {
            continue;
        }
        dfs_visit(
            fid,
            None,
            &safe_root,
            &config,
            contract,
            &mut table,
            &mut id_to_path,
            &mut colors,
            &mut stack,
            &mut component_meta,
            &mut files_analyzed,
            &mut diagnostics,
        );
    }

    let mut components = Vec::new();
    for (fid, meta) in &component_meta {
        if let Some(key) = table.get(*fid) {
            if let Some(rest) = key.strip_prefix("components/") {
                let comp_name = TEMPLATE_EXTENSIONS
                    .iter()
                    .fold(rest, |acc, ext| acc.strip_suffix(ext).unwrap_or(acc))
                    .replace('/', ".");
                let mut slots: Vec<String> = meta.slots.iter().cloned().collect();
                slots.sort();
                components.push(DiscoveredComponent {
                    name: comp_name,
                    file_key: key.to_string(),
                    props: meta.props.clone(),
                    slots,
                });
            }
        }
    }
    components.sort_by(|a, b| a.name.cmp(&b.name));

    AnalysisResult {
        table,
        diagnostics,
        files_analyzed,
        components,
    }
}

fn collect_template_paths(
    dir: &Path,
    max_files: usize,
    out: &mut Vec<PathBuf>,
    diagnostics: &mut DiagnosticBag,
) {
    if out.len() >= max_files {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut sorted_entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    sorted_entries.sort();

    for path in sorted_entries {
        if out.len() >= max_files {
            diagnostics.push(
                Diagnostic::warning(
                    "BLADE-W002",
                    format!("Jumlah file template mencapai batas maksimum ({max_files})"),
                )
                .with_hint("Naikkan AnalyzerConfig::max_files jika jumlah template melebihi batas"),
            );
            return;
        }
        if path.is_dir() {
            collect_template_paths(&path, max_files, out, diagnostics);
        } else if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
            if TEMPLATE_EXTENSIONS.iter().any(|ext| name.ends_with(ext)) {
                out.push(path);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn dfs_visit(
    fid: FileId,
    incoming_span: Option<SourceSpan>,
    safe_root: &SafeIncludeRoot,
    config: &AnalyzerConfig,
    contract: Option<&dyn ComponentContract>,
    table: &mut SourceTable,
    id_to_path: &mut HashMap<FileId, PathBuf>,
    colors: &mut HashMap<FileId, VisitColor>,
    stack: &mut Vec<FileId>,
    component_meta: &mut HashMap<FileId, ComponentMeta>,
    files_analyzed: &mut usize,
    diagnostics: &mut DiagnosticBag,
) {
    match colors.get(&fid).copied().unwrap_or(VisitColor::Unvisited) {
        VisitColor::Visited => return,
        VisitColor::Visiting => {
            let mut chain: Vec<String> = stack
                .iter()
                .map(|id| table.get(*id).unwrap_or("<unknown>").to_string())
                .collect();
            chain.push(table.get(fid).unwrap_or("<unknown>").to_string());
            let mut diag = Diagnostic::error(
                "BLADE-E006",
                format!("Siklus include/extends terdeteksi: {}", chain.join(" -> ")),
            )
            .with_hint("Pecah ketergantungan sirkular antar template/partial");
            if let Some(span) = incoming_span {
                diag = diag.with_span(span);
            }
            diagnostics.push(diag);
            return;
        }
        VisitColor::Unvisited => {}
    }

    if stack.len() >= config.max_depth {
        let mut diag = Diagnostic::error(
            "BLADE-E005",
            format!(
                "Kedalaman include/extends melebihi batas maksimum ({})",
                config.max_depth
            ),
        );
        if let Some(span) = incoming_span {
            diag = diag.with_span(span);
        }
        diagnostics.push(diag);
        return;
    }

    let Some(path) = id_to_path.get(&fid).cloned() else {
        return;
    };

    let meta = match fs::metadata(&path) {
        Ok(m) => m,
        Err(e) => {
            diagnostics.push(Diagnostic::error(
                "BLADE-E002",
                format!("Gagal membaca metadata '{}': {}", path.display(), e),
            ));
            colors.insert(fid, VisitColor::Visited);
            return;
        }
    };

    if meta.len() > config.max_file_bytes {
        let mut diag = Diagnostic::error(
            "BLADE-E004",
            format!(
                "Ukuran template '{}' ({} bytes) melebihi batas maksimum {} bytes",
                table.get(fid).unwrap_or("<unknown>"),
                meta.len(),
                config.max_file_bytes
            ),
        );
        if let Some(span) = incoming_span {
            diag = diag.with_span(span);
        }
        diagnostics.push(diag);
        colors.insert(fid, VisitColor::Visited);
        return;
    }

    let source = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => {
            diagnostics.push(Diagnostic::error(
                "BLADE-E002",
                format!("Gagal membaca template '{}': {}", path.display(), e),
            ));
            colors.insert(fid, VisitColor::Visited);
            return;
        }
    };

    stack.push(fid);
    colors.insert(fid, VisitColor::Visiting);
    *files_analyzed += 1;

    match parse(&source) {
        Ok(ast) => {
            let mut seen_sections = HashSet::new();
            let mut edges = Vec::new();
            inspect_ast(
                &ast,
                fid,
                &source,
                config.strict_slots,
                contract,
                &mut seen_sections,
                &mut edges,
                diagnostics,
            );

            for edge in edges {
                let edge_span = SourceSpan::from_byte_range(fid, &source, edge.start, edge.end);
                match safe_root.resolve(&edge.target, config.max_file_bytes) {
                    Ok((target_path, target_key)) => {
                        match table.intern(target_key) {
                            Ok(target_id) => {
                                id_to_path.entry(target_id).or_insert(target_path);
                                dfs_visit(
                                    target_id,
                                    Some(edge_span),
                                    safe_root,
                                    config,
                                    contract,
                                    table,
                                    id_to_path,
                                    colors,
                                    stack,
                                    component_meta,
                                    files_analyzed,
                                    diagnostics,
                                );
                            }
                            Err(e) => {
                                diagnostics.push(
                                    Diagnostic::error("BLADE-E004", e.to_string())
                                        .with_span(edge_span),
                                );
                            }
                        }
                    }
                    Err(diag) => {
                        if edge.kind == EdgeKind::OptionalIf && diag.code == "BLADE-E002" {
                            continue;
                        }
                        diagnostics.push(diag.with_span(edge_span));
                    }
                }
            }
        }
        Err(err) => {
            let mut diag = Diagnostic::error("BLADE-E001", format!("Parse error: {}", err.message));
            if let Some(s) = err.span {
                diag = diag.with_span(SourceSpan::from_byte_range(fid, &source, s.start, s.end));
            }
            diagnostics.push(diag);
        }
    }

    // Arena AST + Component Slot edges (Core 2 + Core 3)
    match parse_arena(fid, Arc::from(source.as_str()), ArenaLimits::default()) {
        Ok(arena_tpl) => {
            component_meta.insert(
                fid,
                ComponentMeta {
                    slots: arena_tpl.declared_slots(),
                    props: arena_tpl.declared_props(),
                },
            );
            let calls = collect_arena_component_calls(&arena_tpl);
            for call in calls {
                let call_span = SourceSpan::from_byte_range(fid, &source, call.start, call.end);
                match safe_root.resolve(&call.target_logical, config.max_file_bytes) {
                    Ok((target_path, target_key)) => match table.intern(target_key) {
                        Ok(target_id) => {
                            id_to_path.entry(target_id).or_insert(target_path);
                            dfs_visit(
                                target_id,
                                Some(call_span),
                                safe_root,
                                config,
                                contract,
                                table,
                                id_to_path,
                                colors,
                                stack,
                                component_meta,
                                files_analyzed,
                                diagnostics,
                            );
                            if let Some(meta) = component_meta.get(&target_id) {
                                for (prop_name, required) in &meta.props {
                                    if *required && !call.passed_props.contains(prop_name) {
                                        diagnostics.push(
                                            Diagnostic::error(
                                                "BLADE-E011",
                                                format!(
                                                    "Komponen <x-{}> membutuhkan prop wajib '{}'",
                                                    call.comp_name, prop_name
                                                ),
                                            )
                                            .with_span(call_span),
                                        );
                                    }
                                }
                                for (sname, s_start, s_end) in &call.passed_slots {
                                    if !meta.slots.contains(sname) {
                                        let slot_span = SourceSpan::from_byte_range(
                                            fid, &source, *s_start, *s_end,
                                        );
                                        let msg = format!(
                                            "Slot <x-slot:{}> tidak ditemukan pada komponen <x-{}>",
                                            sname, call.comp_name
                                        );
                                        let diag = if config.strict_slots {
                                            Diagnostic::error("BLADE-E012", msg)
                                        } else {
                                            Diagnostic::warning("BLADE-E012", msg)
                                        }
                                        .with_span(slot_span);
                                        diagnostics.push(diag);
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            diagnostics.push(
                                Diagnostic::error("BLADE-E004", e.to_string()).with_span(call_span),
                            );
                        }
                    },
                    Err(diag) => {
                        let mapped = if diag.code == "BLADE-E002" {
                            Diagnostic::error(
                                "BLADE-E010",
                                format!("Komponen <x-{}> tidak ditemukan", call.comp_name),
                            )
                        } else {
                            diag
                        };
                        diagnostics.push(mapped.with_span(call_span));
                    }
                }
            }
        }
        Err(err_bag) => {
            for d in err_bag.items {
                diagnostics.push(d);
            }
        }
    }

    stack.pop();
    colors.insert(fid, VisitColor::Visited);
}

fn collect_arena_component_calls(tpl: &ArenaTemplate) -> Vec<ComponentCallSite> {
    let mut calls = Vec::new();
    for (idx, node) in tpl.nodes.iter().enumerate() {
        if let ArenaNodeKind::Component { name, .. } = node.kind {
            let comp_name = tpl.slice(name).to_string();
            let target_logical = format!("components.{comp_name}");
            let nid = crate::arena::NodeId(idx as u32);
            let mut passed_props = HashSet::new();
            for attr in tpl.node_attrs(nid) {
                passed_props.insert(tpl.slice(attr.name).to_string());
            }
            let mut passed_slots = Vec::new();
            for &cid in tpl.node_children(nid) {
                let cnode = tpl.node(cid);
                if let ArenaNodeKind::Slot { name: sname_span } = cnode.kind {
                    passed_slots.push((
                        tpl.slice(sname_span).to_string(),
                        cnode.span.start as usize,
                        cnode.span.end as usize,
                    ));
                }
            }
            calls.push(ComponentCallSite {
                comp_name,
                target_logical,
                passed_props,
                passed_slots,
                start: node.span.start as usize,
                end: node.span.end as usize,
            });
        }
    }
    calls
}

#[allow(clippy::too_many_arguments)]
fn inspect_ast<'a>(
    ast: &TemplateAst<'a>,
    fid: FileId,
    source: &str,
    strict_slots: bool,
    contract: Option<&dyn ComponentContract>,
    seen_sections: &mut HashSet<String>,
    edges: &mut Vec<IncludeEdge>,
    diagnostics: &mut DiagnosticBag,
) {
    inspect_nodes(
        &ast.nodes,
        fid,
        source,
        strict_slots,
        contract,
        seen_sections,
        edges,
        diagnostics,
    );
}

#[allow(clippy::too_many_arguments)]
fn inspect_nodes<'a>(
    nodes: &[Node<'a>],
    fid: FileId,
    source: &str,
    strict_slots: bool,
    contract: Option<&dyn ComponentContract>,
    seen_sections: &mut HashSet<String>,
    edges: &mut Vec<IncludeEdge>,
    diagnostics: &mut DiagnosticBag,
) {
    for node in nodes {
        match node {
            Node::Section { name, body, span, .. } => {
                let normalized = name.trim().trim_matches('\'').trim_matches('"').to_string();
                if !normalized.is_empty() && !seen_sections.insert(normalized.clone()) {
                    diagnostics.push(
                        Diagnostic::warning(
                            "BLADE-W001",
                            format!("Duplikasi @section('{}') dalam template yang sama", normalized),
                        )
                        .with_span(SourceSpan::from_byte_range(fid, source, span.start, span.end))
                        .with_hint("Gunakan nama @section yang unik atau gabungkan kontennya"),
                    );
                }
                inspect_nodes(
                    body,
                    fid,
                    source,
                    strict_slots,
                    contract,
                    seen_sections,
                    edges,
                    diagnostics,
                );
            }
            Node::InlineDirective { name, args, span } => {
                if let Some((target, kind)) = extract_include_target(name, *args) {
                    edges.push(IncludeEdge {
                        target,
                        kind,
                        start: span.start,
                        end: span.end,
                    });
                }
            }
            Node::If { branches, else_body, .. } => {
                for b in branches {
                    inspect_nodes(
                        &b.body,
                        fid,
                        source,
                        strict_slots,
                        contract,
                        seen_sections,
                        edges,
                        diagnostics,
                    );
                }
                if let Some(eb) = else_body {
                    inspect_nodes(
                        eb,
                        fid,
                        source,
                        strict_slots,
                        contract,
                        seen_sections,
                        edges,
                        diagnostics,
                    );
                }
            }
            Node::ForEach { body, empty_body, .. } => {
                inspect_nodes(
                    body,
                    fid,
                    source,
                    strict_slots,
                    contract,
                    seen_sections,
                    edges,
                    diagnostics,
                );
                if let Some(eb) = empty_body {
                    inspect_nodes(
                        eb,
                        fid,
                        source,
                        strict_slots,
                        contract,
                        seen_sections,
                        edges,
                        diagnostics,
                    );
                }
            }
            Node::For { body, .. }
            | Node::StackOp { body, .. }
            | Node::Once { body, .. }
            | Node::ErrorBlock { body, .. }
            | Node::Fragment { body, .. } => {
                inspect_nodes(
                    body,
                    fid,
                    source,
                    strict_slots,
                    contract,
                    seen_sections,
                    edges,
                    diagnostics,
                );
            }
            Node::Switch { cases, default_body, .. } => {
                for c in cases {
                    inspect_nodes(
                        &c.body,
                        fid,
                        source,
                        strict_slots,
                        contract,
                        seen_sections,
                        edges,
                        diagnostics,
                    );
                }
                if let Some(db) = default_body {
                    inspect_nodes(
                        db,
                        fid,
                        source,
                        strict_slots,
                        contract,
                        seen_sections,
                        edges,
                        diagnostics,
                    );
                }
            }
            Node::Component {
                name,
                raw_attrs,
                slots,
                body,
                span,
                ..
            } => {
                if let Some(c) = contract {
                    let slot_names: Vec<&str> = slots.iter().map(|s| s.name).collect();
                    let span = SourceSpan::from_byte_range(fid, source, span.start, span.end);
                    c.check_component(
                        name,
                        raw_attrs,
                        &slot_names,
                        Some(span),
                        strict_slots,
                        diagnostics,
                    );
                }
                for slot in slots {
                    inspect_nodes(
                        &slot.body,
                        fid,
                        source,
                        strict_slots,
                        contract,
                        seen_sections,
                        edges,
                        diagnostics,
                    );
                }
                inspect_nodes(
                    body,
                    fid,
                    source,
                    strict_slots,
                    contract,
                    seen_sections,
                    edges,
                    diagnostics,
                );
            }
            Node::Text { .. } | Node::Comment { .. } | Node::Echo { .. } => {}
        }
    }
}

fn extract_include_target(directive: &str, args: Option<&str>) -> Option<(String, EdgeKind)> {
    let raw = args?.trim();
    match directive {
        "extends" | "include" => {
            let first = split_first_arg(raw);
            extract_string_literal(first).map(|s| (s, EdgeKind::Required))
        }
        "includeIf" => {
            let first = split_first_arg(raw);
            extract_string_literal(first).map(|s| (s, EdgeKind::OptionalIf))
        }
        "includeWhen" | "includeUnless" => {
            let rest = raw.split_once(',')?.1.trim();
            let second = split_first_arg(rest);
            extract_string_literal(second).map(|s| (s, EdgeKind::Required))
        }
        _ => None,
    }
}

fn split_first_arg(s: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut depth = 0usize;
    for (i, ch) in s.char_indices() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '(' | '[' | '{' if !in_single && !in_double => depth += 1,
            ')' | ']' | '}' if !in_single && !in_double && depth > 0 => depth -= 1,
            ',' if !in_single && !in_double && depth == 0 => return s[..i].trim(),
            _ => {}
        }
    }
    s.trim()
}

fn extract_string_literal(s: &str) -> Option<String> {
    let s = s.trim();
    if (s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2)
        || (s.starts_with('"') && s.ends_with('"') && s.len() >= 2)
    {
        Some(s[1..s.len() - 1].to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("pakem_blade_analyzer_{label}_{nanos}"));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn write_tpl(root: &Path, rel: &str, content: &str) {
        let p = root.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(p, content).expect("write template");
    }

    #[test]
    fn diamond_include_passes_with_zero_errors_and_warnings() {
        let dir = make_temp_dir("diamond");
        write_tpl(&dir, "index.blade.rs", "@include('header')\n@include('footer')");
        write_tpl(&dir, "header.blade.rs", "@include('icon')");
        write_tpl(&dir, "footer.blade.rs", "@include('icon')");
        write_tpl(&dir, "icon.blade.rs", "<svg/>");

        let res = analyze_dir(&dir);
        assert!(
            !res.diagnostics.has_errors() && res.diagnostics.warning_count() == 0,
            "unexpected diagnostics: {}",
            res.diagnostics.format_all(&res.table)
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn direct_self_cycle_emits_blade_e006() {
        let dir = make_temp_dir("self_cycle");
        write_tpl(&dir, "a.blade.rs", "@include('a')");

        let res = analyze_dir(&dir);
        assert!(res.diagnostics.has_errors());
        let formatted = res.diagnostics.format_all(&res.table);
        assert!(formatted.contains("BLADE-E006"), "got: {formatted}");
        assert!(formatted.contains("a.blade.rs -> a.blade.rs"), "got: {formatted}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn indirect_cycle_emits_exact_chain_in_blade_e006() {
        let dir = make_temp_dir("indirect_cycle");
        write_tpl(&dir, "a.blade.rs", "@include('b')");
        write_tpl(&dir, "b.blade.rs", "@include('c')");
        write_tpl(&dir, "c.blade.rs", "@include('a')");

        let res = analyze_dir(&dir);
        assert!(res.diagnostics.has_errors());
        let formatted = res.diagnostics.format_all(&res.table);
        assert!(formatted.contains("BLADE-E006"), "got: {formatted}");
        assert!(
            formatted.contains("a.blade.rs -> b.blade.rs -> c.blade.rs -> a.blade.rs"),
            "got: {formatted}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn traversal_attacks_emit_blade_e003() {
        let dir = make_temp_dir("traversal");
        write_tpl(&dir, "ok.blade.rs", "<p>ok</p>");
        let guard = SafeIncludeRoot::new(&dir).expect("safe root");

        for bad in ["../../etc/passwd", "/etc/passwd", "a\0b"] {
            let err = guard.resolve(bad, DEFAULT_MAX_FILE_BYTES).expect_err("must reject");
            assert_eq!(err.code, "BLADE-E003", "input {bad:?} gave {err:?}");
        }

        // Also test symlink pointing outside root if OS/permissions allow creating symlinks
        let outside = make_temp_dir("outside");
        write_tpl(&outside, "secret.blade.rs", "secret");
        let link_path = dir.join("escape.blade.rs");
        let symlink_created = {
            #[cfg(windows)]
            {
                std::os::windows::fs::symlink_file(outside.join("secret.blade.rs"), &link_path).is_ok()
            }
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(outside.join("secret.blade.rs"), &link_path).is_ok()
            }
        };
        if symlink_created {
            let err = guard
                .resolve("escape", DEFAULT_MAX_FILE_BYTES)
                .expect_err("symlink escape must be rejected");
            assert_eq!(err.code, "BLADE-E003", "symlink gave {err:?}");
        }

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn normalization_maps_variants_to_same_file_id() {
        let dir = make_temp_dir("norm");
        write_tpl(&dir, "partials/nav.blade.rs", "<nav/>");
        let guard = SafeIncludeRoot::new(&dir).expect("safe root");
        let mut table = SourceTable::new();

        let (_, k1) = guard.resolve("./partials/nav", DEFAULT_MAX_FILE_BYTES).expect("k1");
        let (_, k2) = guard.resolve("partials/nav", DEFAULT_MAX_FILE_BYTES).expect("k2");
        let (_, k3) = guard.resolve("partials.nav", DEFAULT_MAX_FILE_BYTES).expect("k3");

        let id1 = table.intern(k1).unwrap();
        let id2 = table.intern(k2).unwrap();
        let id3 = table.intern(k3).unwrap();
        assert_eq!(id1, id2);
        assert_eq!(id2, id3);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn depth_bound_rejects_chain_of_40_with_blade_e005() {
        let dir = make_temp_dir("depth");
        for i in 0..40 {
            let content = if i < 39 {
                format!("@include('n{}')", i + 1)
            } else {
                "<p>leaf</p>".to_string()
            };
            write_tpl(&dir, &format!("n{i}.blade.rs"), &content);
        }

        let res = analyze_dir(&dir);
        assert!(res.diagnostics.has_errors());
        let formatted = res.diagnostics.format_all(&res.table);
        assert!(formatted.contains("BLADE-E005"), "got: {formatted}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_file_rejected_with_blade_e004() {
        let dir = make_temp_dir("oversize");
        write_tpl(&dir, "big.blade.rs", &"x".repeat(256));

        let cfg = AnalyzerConfig {
            max_file_bytes: 128,
            ..AnalyzerConfig::default()
        };
        let res = analyze_dir_with_config(&dir, cfg, None);
        assert!(res.diagnostics.has_errors());
        let formatted = res.diagnostics.format_all(&res.table);
        assert!(formatted.contains("BLADE-E004"), "got: {formatted}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn duplicate_section_emits_blade_w001_and_missing_include_emits_blade_e002() {
        let dir = make_temp_dir("contracts");
        write_tpl(
            &dir,
            "page.blade.rs",
            "@section('content')\na\n@endsection\n@section('content')\nb\n@endsection\n@include('missing')",
        );

        let res = analyze_dir(&dir);
        assert_eq!(res.diagnostics.warning_count(), 1);
        assert!(res.diagnostics.has_errors());
        let formatted = res.diagnostics.format_all(&res.table);
        assert!(formatted.contains("BLADE-W001"), "got: {formatted}");
        assert!(formatted.contains("BLADE-E002"), "got: {formatted}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dot_blade_extension_is_discovered_and_resolved() {
        let dir = make_temp_dir("dot_blade");
        write_tpl(&dir, "home.blade", "@include('partials.card')");
        write_tpl(&dir, "partials/card.blade", "<div>card</div>");

        let res = analyze_dir(&dir);
        assert!(
            !res.diagnostics.has_errors() && res.diagnostics.warning_count() == 0,
            "unexpected diagnostics: {}",
            res.diagnostics.format_all(&res.table)
        );
        assert_eq!(res.files_analyzed, 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn component_slot_typo_missing_prop_and_recursive_component_diagnostics() {
        let dir = make_temp_dir("comp_diag");
        write_tpl(
            &dir,
            "components/card.blade.rs",
            "@props(['title'])\n<div><h1>{{ $title }}</h1><header>{!! $slot_header !!}</header>{!! $slot !!}</div>",
        );
        write_tpl(
            &dir,
            "page.blade.rs",
            "<x-card><x-slot:haeder>Oops</x-slot:haeder>Body</x-card>",
        );
        write_tpl(
            &dir,
            "components/self.blade.rs",
            "<div><x-self /></div>",
        );

        let res = analyze_dir(&dir);
        assert!(res.diagnostics.has_errors());
        let formatted = res.diagnostics.format_all(&res.table);
        assert!(formatted.contains("BLADE-E011"), "missing prop expected: {formatted}");
        assert!(formatted.contains("BLADE-E012"), "slot typo expected: {formatted}");
        assert!(formatted.contains("BLADE-E006"), "recursive component expected: {formatted}");

        let _ = fs::remove_dir_all(&dir);
    }
}
