//! Pakem Blade Compiler V2 — Compiled Template & Cache (Phase 5)
//!
//! Menyimpan representasi terkompilasi ([`CompiledTemplate`]) yang bersifat owned (`'static`),
//! berversi ([`CACHE_FORMAT_VERSION`]), dan thread-safe agar template tidak perlu di-lex/parse
//! ulang pada setiap request.

use crate::ast::{ConditionalKind, Node, StackOpKind, TemplateAst};
use crate::lexer::{BladeError, Span};
use crate::parser::parse;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

/// Versi format representasi terkompilasi; dinaikkan jika struktur [`CompiledNode`] berubah.
pub const CACHE_FORMAT_VERSION: u32 = 1;

/// Mode operasi cache template.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheMode {
    /// Mode development: mengecek perubahan `source_hash` dan `dep_hashes` setiap lookup.
    Development,
    /// Mode production: langsung menggunakan entry cache yang ada sampai di-invalidate manual.
    Production,
}

/// Hasil lookup cache untuk observabilitas dan pengujian.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheLookup {
    Hit,
    Miss,
}

/// Statistik ringkas penggunaan [`TemplateCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub entries: usize,
}

/// Key unik cache berdasarkan identitas template dan konfigurasi compiler.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey {
    pub template_id: String,
    pub config_hash: u64,
}

/// Representasi terkompilasi owned dari satu template Blade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledTemplate {
    pub version: u32,
    pub source_hash: u64,
    pub dependencies: Vec<String>,
    pub nodes: Vec<CompiledNode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompiledNode {
    Text(String),
    Echo {
        expr: String,
        escaped: bool,
    },
    If {
        branches: Vec<CompiledBranch>,
        else_body: Option<Vec<CompiledNode>>,
    },
    ForEach {
        expr: String,
        body: Vec<CompiledNode>,
        empty_body: Option<Vec<CompiledNode>>,
    },
    For {
        expr: String,
        body: Vec<CompiledNode>,
    },
    Switch {
        expr: String,
        cases: Vec<CompiledSwitchCase>,
        default_body: Option<Vec<CompiledNode>>,
    },
    Section {
        name: String,
        inline_value: Option<String>,
        body: Vec<CompiledNode>,
    },
    StackOp {
        kind: StackOpKind,
        name: String,
        body: Vec<CompiledNode>,
    },
    Once {
        span_start: usize,
        body: Vec<CompiledNode>,
    },
    ErrorBlock {
        field: String,
        body: Vec<CompiledNode>,
    },
    Fragment {
        name: String,
        body: Vec<CompiledNode>,
        span: Span,
    },
    InlineDirective {
        name: String,
        args: Option<String>,
        span: Span,
    },
    Component {
        name: String,
        raw_attrs: String,
        slots: Vec<CompiledSlot>,
        body: Vec<CompiledNode>,
        self_closing: bool,
        span: Span,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledBranch {
    pub kind: ConditionalKind,
    pub condition: Option<String>,
    pub body: Vec<CompiledNode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledSwitchCase {
    pub value: String,
    pub body: Vec<CompiledNode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledSlot {
    pub name: String,
    pub body: Vec<CompiledNode>,
}

/// Hitung hash FNV-1a 64-bit deterministik untuk konten template.
pub fn hash_source(source: &str) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;
    let mut hash = FNV_OFFSET;
    for &b in source.as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Kompilasi source template menjadi [`CompiledTemplate`] dan kumpulkan daftar dependensi.
pub fn compile_source(source: &str) -> Result<CompiledTemplate, BladeError> {
    let ast = parse(source)?;
    let mut deps = HashSet::new();
    let nodes = compile_nodes(&ast, &mut deps);
    let mut dependencies: Vec<String> = deps.into_iter().collect();
    dependencies.sort();

    Ok(CompiledTemplate {
        version: CACHE_FORMAT_VERSION,
        source_hash: hash_source(source),
        dependencies,
        nodes,
    })
}

fn compile_nodes(ast: &TemplateAst<'_>, deps: &mut HashSet<String>) -> Vec<CompiledNode> {
    convert_slice(&ast.nodes, deps)
}

fn convert_slice(nodes: &[Node<'_>], deps: &mut HashSet<String>) -> Vec<CompiledNode> {
    let mut out = Vec::with_capacity(nodes.len());
    for node in nodes {
        match node {
            Node::Text { text, .. } => out.push(CompiledNode::Text((*text).to_string())),
            Node::Comment { .. } => {}
            Node::Echo { expr, escaped, .. } => out.push(CompiledNode::Echo {
                expr: (*expr).to_string(),
                escaped: *escaped,
            }),
            Node::If {
                branches,
                else_body,
                ..
            } => out.push(CompiledNode::If {
                branches: branches
                    .iter()
                    .map(|b| CompiledBranch {
                        kind: b.kind,
                        condition: b.condition.map(str::to_string),
                        body: convert_slice(&b.body, deps),
                    })
                    .collect(),
                else_body: else_body.as_ref().map(|eb| convert_slice(eb, deps)),
            }),
            Node::ForEach {
                expr,
                body,
                empty_body,
                ..
            } => out.push(CompiledNode::ForEach {
                expr: (*expr).to_string(),
                body: convert_slice(body, deps),
                empty_body: empty_body.as_ref().map(|eb| convert_slice(eb, deps)),
            }),
            Node::For { expr, body, .. } => out.push(CompiledNode::For {
                expr: (*expr).to_string(),
                body: convert_slice(body, deps),
            }),
            Node::Switch {
                expr,
                cases,
                default_body,
                ..
            } => out.push(CompiledNode::Switch {
                expr: (*expr).to_string(),
                cases: cases
                    .iter()
                    .map(|c| CompiledSwitchCase {
                        value: c.value.to_string(),
                        body: convert_slice(&c.body, deps),
                    })
                    .collect(),
                default_body: default_body.as_ref().map(|db| convert_slice(db, deps)),
            }),
            Node::Section {
                name,
                inline_value,
                body,
                ..
            } => out.push(CompiledNode::Section {
                name: (*name).to_string(),
                inline_value: inline_value.map(str::to_string),
                body: convert_slice(body, deps),
            }),
            Node::StackOp {
                kind, name, body, ..
            } => out.push(CompiledNode::StackOp {
                kind: *kind,
                name: (*name).to_string(),
                body: convert_slice(body, deps),
            }),
            Node::Once { body, span } => out.push(CompiledNode::Once {
                span_start: span.start,
                body: convert_slice(body, deps),
            }),
            Node::ErrorBlock { field, body, .. } => out.push(CompiledNode::ErrorBlock {
                field: (*field).to_string(),
                body: convert_slice(body, deps),
            }),
            Node::Fragment { name, body, span } => out.push(CompiledNode::Fragment {
                name: (*name).to_string(),
                body: convert_slice(body, deps),
                span: *span,
            }),
            Node::InlineDirective { name, args, span } => {
                collect_inline_dep(name, *args, deps);
                out.push(CompiledNode::InlineDirective {
                    name: (*name).to_string(),
                    args: args.map(str::to_string),
                    span: *span,
                });
            }
            Node::Component {
                name,
                raw_attrs,
                slots,
                body,
                self_closing,
                span,
            } => {
                deps.insert(format!("component:{}", name));
                out.push(CompiledNode::Component {
                    name: (*name).to_string(),
                    raw_attrs: (*raw_attrs).to_string(),
                    slots: slots
                        .iter()
                        .map(|s| CompiledSlot {
                            name: s.name.to_string(),
                            body: convert_slice(&s.body, deps),
                        })
                        .collect(),
                    body: convert_slice(body, deps),
                    self_closing: *self_closing,
                    span: *span,
                });
            }
        }
    }
    out
}

fn collect_inline_dep(name: &str, args: Option<&str>, deps: &mut HashSet<String>) {
    let Some(raw) = args else { return };
    match name {
        "extends" => {
            let dep = strip_quotes(raw);
            if !dep.is_empty() {
                deps.insert(dep.to_string());
            }
        }
        "include" | "includeIf" => {
            if let Some(first) = crate::BladeContext::split_arguments(raw).first() {
                let dep = strip_quotes(first);
                if !dep.is_empty() {
                    deps.insert(dep.to_string());
                }
            }
        }
        "includeWhen" | "includeUnless" => {
            let parts = crate::BladeContext::split_arguments(raw);
            if let Some(second) = parts.get(1) {
                let dep = strip_quotes(second);
                if !dep.is_empty() {
                    deps.insert(dep.to_string());
                }
            }
        }
        _ => {}
    }
}

fn strip_quotes(raw: &str) -> &str {
    let t = raw.trim();
    if t.len() >= 2
        && ((t.starts_with('\'') && t.ends_with('\'')) || (t.starts_with('"') && t.ends_with('"')))
    {
        &t[1..t.len() - 1]
    } else {
        t
    }
}

#[derive(Clone)]
struct CacheEntry {
    compiled: Arc<CompiledTemplate>,
    dep_hashes: Vec<(String, Option<u64>)>,
}

struct CacheInner {
    entries: HashMap<CacheKey, CacheEntry>,
    hits: u64,
    misses: u64,
}

/// Cache thread-safe untuk menyimpan [`CompiledTemplate`] beserta pelacakan dependensi.
pub struct TemplateCache {
    mode: CacheMode,
    inner: RwLock<CacheInner>,
}

impl TemplateCache {
    pub fn new(mode: CacheMode) -> Self {
        Self {
            mode,
            inner: RwLock::new(CacheInner {
                entries: HashMap::new(),
                hits: 0,
                misses: 0,
            }),
        }
    }

    pub fn mode(&self) -> CacheMode {
        self.mode
    }

    /// Ambil dari cache jika valid, atau kompilasi ulang lalu simpan ke cache.
    pub fn get_or_compile<F>(
        &self,
        template_id: &str,
        source: &str,
        config_hash: u64,
        resolve_dep_hash: F,
    ) -> Result<(Arc<CompiledTemplate>, CacheLookup), BladeError>
    where
        F: Fn(&str) -> Option<u64>,
    {
        self.get_or_compile_with_deps(template_id, source, config_hash, resolve_dep_hash, |_| None)
    }

    /// Ambil dari cache jika valid, atau kompilasi ulang dengan pelacakan dependensi transitif
    /// (mis. `child` -> `@extends('layouts.app')` -> `@include('partials.nav')`).
    ///
    /// Menggunakan `HashSet` *visited* agar aman dari circular `@include` / `@extends`.
    pub fn get_or_compile_with_deps<'a, F, G>(
        &self,
        template_id: &str,
        source: &str,
        config_hash: u64,
        resolve_dep_hash: F,
        resolve_dep_source: G,
    ) -> Result<(Arc<CompiledTemplate>, CacheLookup), BladeError>
    where
        F: Fn(&str) -> Option<u64>,
        G: Fn(&str) -> Option<std::borrow::Cow<'a, str>>,
    {
        let key = CacheKey {
            template_id: template_id.to_string(),
            config_hash,
        };
        let src_hash = hash_source(source);

        // Fast-path read lock
        if let Ok(guard) = self.inner.read()
            && let Some(entry) = guard.entries.get(&key)
            && entry.compiled.version == CACHE_FORMAT_VERSION
        {
            let valid = match self.mode {
                CacheMode::Production => true,
                CacheMode::Development => {
                    entry.compiled.source_hash == src_hash
                        && entry
                            .dep_hashes
                            .iter()
                            .all(|(dep, prev_h)| resolve_dep_hash(dep) == *prev_h)
                }
            };
            if valid {
                let compiled = Arc::clone(&entry.compiled);
                drop(guard);
                if let Ok(mut w) = self.inner.write() {
                    w.hits += 1;
                }
                return Ok((compiled, CacheLookup::Hit));
            }
        }

        // Cache miss atau terinvalidasi -> kompilasi
        let compiled = Arc::new(compile_source(source)?);
        let mut dep_hashes: Vec<(String, Option<u64>)> = Vec::new();
        let mut visited: std::collections::HashSet<String> = std::collections::HashSet::new();
        visited.insert(template_id.to_string());
        let mut queue: std::collections::VecDeque<String> = compiled
            .dependencies
            .iter()
            .cloned()
            .collect();

        while let Some(dep) = queue.pop_front() {
            if !visited.insert(dep.clone()) {
                continue;
            }
            let dep_hash = resolve_dep_hash(&dep);
            dep_hashes.push((dep.clone(), dep_hash));

            // Telusuri dependensi transitif hanya jika resolver menyediakan source
            if let Some(dep_src) = resolve_dep_source(&dep) {
                if let Ok(dep_compiled) = compile_source(&dep_src) {
                    for nested in dep_compiled.dependencies {
                        if !visited.contains(&nested) {
                            queue.push_back(nested);
                        }
                    }
                }
            }
        }

        if let Ok(mut guard) = self.inner.write() {
            guard.misses += 1;
            guard.entries.insert(
                key,
                CacheEntry {
                    compiled: Arc::clone(&compiled),
                    dep_hashes,
                },
            );
        }

        Ok((compiled, CacheLookup::Miss))
    }

    /// Hapus semua entry cache yang cocok dengan `template_id` (untuk semua `config_hash`).
    pub fn invalidate(&self, template_id: &str) {
        if let Ok(mut guard) = self.inner.write() {
            guard.entries.retain(|k, _| k.template_id != template_id);
        }
    }

    /// Kosongkan seluruh cache.
    pub fn clear(&self) {
        if let Ok(mut guard) = self.inner.write() {
            guard.entries.clear();
        }
    }

    /// Ambil statistik hit/miss dan jumlah entry.
    pub fn stats(&self) -> CacheStats {
        if let Ok(guard) = self.inner.read() {
            CacheStats {
                hits: guard.hits,
                misses: guard.misses,
                entries: guard.entries.len(),
            }
        } else {
            CacheStats::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cache_hit_miss_and_stats() {
        let cache = TemplateCache::new(CacheMode::Development);
        let src = "<h1>{{ $title }}</h1>";

        let (c1, l1) = cache.get_or_compile("home", src, 0, |_| None).unwrap();
        assert_eq!(l1, CacheLookup::Miss);
        assert_eq!(c1.version, CACHE_FORMAT_VERSION);

        let (c2, l2) = cache.get_or_compile("home", src, 0, |_| None).unwrap();
        assert_eq!(l2, CacheLookup::Hit);
        assert!(Arc::ptr_eq(&c1, &c2));

        let st = cache.stats();
        assert_eq!(st.misses, 1);
        assert_eq!(st.hits, 1);
        assert_eq!(st.entries, 1);
    }

    #[test]
    fn test_cache_invalidation_on_source_and_dependency_change_in_dev() {
        let cache = TemplateCache::new(CacheMode::Development);
        let src = "@extends('layouts.app')@include('partials.nav')<h1>{{ $title }}</h1>";

        let mut layout_src = "<main>@yield('content')</main>";
        let mut nav_src = "<nav>v1</nav>";

        let (_, l1) = cache
            .get_or_compile("page", src, 1, |dep| match dep {
                "layouts.app" => Some(hash_source(layout_src)),
                "partials.nav" => Some(hash_source(nav_src)),
                _ => None,
            })
            .unwrap();
        assert_eq!(l1, CacheLookup::Miss);

        // Hit ketika source & deps sama
        let (_, l2) = cache
            .get_or_compile("page", src, 1, |dep| match dep {
                "layouts.app" => Some(hash_source(layout_src)),
                "partials.nav" => Some(hash_source(nav_src)),
                _ => None,
            })
            .unwrap();
        assert_eq!(l2, CacheLookup::Hit);

        // Ubah dependency -> harus Miss & recompile
        nav_src = "<nav>v2</nav>";
        let (_, l3) = cache
            .get_or_compile("page", src, 1, |dep| match dep {
                "layouts.app" => Some(hash_source(layout_src)),
                "partials.nav" => Some(hash_source(nav_src)),
                _ => None,
            })
            .unwrap();
        assert_eq!(l3, CacheLookup::Miss);

        // Ubah source utama -> harus Miss & recompile
        let src_v2 = "@extends('layouts.app')@include('partials.nav')<h2>{{ $title }}</h2>";
        let (_, l4) = cache
            .get_or_compile("page", src_v2, 1, |dep| match dep {
                "layouts.app" => Some(hash_source(layout_src)),
                "partials.nav" => Some(hash_source(nav_src)),
                _ => None,
            })
            .unwrap();
        assert_eq!(l4, CacheLookup::Miss);

        let _ = layout_src;
        layout_src = "<main>updated</main>";
        let (_, l5) = cache
            .get_or_compile("page", src_v2, 1, |dep| match dep {
                "layouts.app" => Some(hash_source(layout_src)),
                "partials.nav" => Some(hash_source(nav_src)),
                _ => None,
            })
            .unwrap();
        assert_eq!(l5, CacheLookup::Miss);
    }

    #[test]
    fn test_cache_production_mode_and_manual_invalidate() {
        let cache = TemplateCache::new(CacheMode::Production);
        let (c1, l1) = cache
            .get_or_compile("dash", "<p>v1</p>", 0, |_| None)
            .unwrap();
        assert_eq!(l1, CacheLookup::Miss);

        // Di mode Production, entry tetap Hit walau source berubah sampai di-invalidate manual
        let (c2, l2) = cache
            .get_or_compile("dash", "<p>v2</p>", 0, |_| None)
            .unwrap();
        assert_eq!(l2, CacheLookup::Hit);
        assert!(Arc::ptr_eq(&c1, &c2));

        cache.invalidate("dash");
        let (_, l3) = cache
            .get_or_compile("dash", "<p>v2</p>", 0, |_| None)
            .unwrap();
        assert_eq!(l3, CacheLookup::Miss);
    }

    #[test]
    fn test_cache_key_separates_config_hash() {
        let cache = TemplateCache::new(CacheMode::Production);
        let (_, l1) = cache
            .get_or_compile("x", "<p>hi</p>", 10, |_| None)
            .unwrap();
        let (_, l2) = cache
            .get_or_compile("x", "<p>hi</p>", 20, |_| None)
            .unwrap();
        assert_eq!(l1, CacheLookup::Miss);
        assert_eq!(l2, CacheLookup::Miss);
        assert_eq!(cache.stats().entries, 2);
    }
}
