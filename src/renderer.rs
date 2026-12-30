//! Pakem Blade Compiler V2 — AST Renderer (Phase 4)
//!
//! Mengevaluasi [`TemplateAst`] menjadi HTML dengan tetap mempertahankan semantik
//! ekspresi, escaping default, dan API publik [`BladeEngine`] / [`BladeContext`].
//! Engine regex lama tetap dipertahankan selama fase migrasi untuk uji paritas.

use crate::ast::{ConditionalKind, Node, StackOpKind, TemplateAst};
use crate::cache::{CompiledNode, CompiledTemplate, TemplateCache, hash_source};
use crate::lexer::{BladeError, BladeErrorKind, Span};
use crate::parser::parse;
use crate::{BladeContext, BladeEngine, GLOBAL_DIRECTIVES, ValueLookup};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Write as _;
#[cfg(feature = "indonesian-script")]
use std::fs;

const MAX_RENDER_DEPTH: usize = 25;

/// Resolver template kustom untuk memuat view dari sumber eksternal (misal `ViewFinder` / embedded views).
pub trait TemplateResolver {
    fn resolve(&self, name: &str) -> Option<Cow<'_, str>>;
}

struct EngineResolver<'a>(&'a BladeEngine);

impl<'a> TemplateResolver for EngineResolver<'a> {
    fn resolve(&self, name: &str) -> Option<Cow<'_, str>> {
        lookup_template(self.0, name).map(Cow::Borrowed)
    }
}

/// Opsi rendering untuk mengontrol HTML escaping (misal plain-text email) dan fragment rendering.
#[derive(Debug, Clone, Copy)]
pub struct RenderOptions<'a> {
    pub escape_html: bool,
    pub fragment: Option<&'a str>,
}

impl Default for RenderOptions<'_> {
    fn default() -> Self {
        Self {
            escape_html: true,
            fragment: None,
        }
    }
}

#[derive(Clone, Copy)]
struct LoopMeta {
    index: usize,
    count: usize,
    depth: usize,
}

enum ScopeValue<'a> {
    Borrowed(&'a Value),
    Index(usize),
    Key(&'a str),
    Owned(Value),
}

struct RenderScope<'a> {
    base: &'a BladeContext,
    locals: Vec<(&'a str, ScopeValue<'a>)>,
    loop_stack: Vec<LoopMeta>,
}

impl<'a> RenderScope<'a> {
    fn new(base: &'a BladeContext) -> Self {
        Self {
            base,
            locals: Vec::new(),
            loop_stack: Vec::new(),
        }
    }

    fn resolve_loop_prop(&self, prop: &str) -> Option<Value> {
        let meta = self.loop_stack.last()?;
        let iter = meta.index + 1;
        match prop {
            "index" => Some(json!(meta.index)),
            "iteration" => Some(json!(iter)),
            "remaining" => Some(json!(meta.count.saturating_sub(iter))),
            "count" => Some(json!(meta.count)),
            "first" => Some(Value::Bool(meta.index == 0)),
            "last" => Some(Value::Bool(meta.index + 1 == meta.count)),
            "even" => Some(Value::Bool(iter % 2 == 0)),
            "odd" => Some(Value::Bool(iter % 2 != 0)),
            "depth" => Some(json!(meta.depth)),
            _ => None,
        }
    }

    fn write_loop_prop(&self, prop: &str, out: &mut String) -> bool {
        let Some(meta) = self.loop_stack.last() else {
            return false;
        };
        let iter = meta.index + 1;
        match prop {
            "index" => {
                let _ = write!(out, "{}", meta.index);
                true
            }
            "iteration" => {
                let _ = write!(out, "{iter}");
                true
            }
            "remaining" => {
                let _ = write!(out, "{}", meta.count.saturating_sub(iter));
                true
            }
            "count" => {
                let _ = write!(out, "{}", meta.count);
                true
            }
            "first" => {
                out.push_str(if meta.index == 0 { "true" } else { "false" });
                true
            }
            "last" => {
                out.push_str(if meta.index + 1 == meta.count { "true" } else { "false" });
                true
            }
            "even" => {
                out.push_str(if iter % 2 == 0 { "true" } else { "false" });
                true
            }
            "odd" => {
                out.push_str(if iter % 2 != 0 { "true" } else { "false" });
                true
            }
            "depth" => {
                let _ = write!(out, "{}", meta.depth);
                true
            }
            _ => false,
        }
    }

    fn lookup_borrowed(&self, key: &str) -> Option<&Value> {
        let clean = key.trim().trim_start_matches('$');
        if self.locals.is_empty() {
            return self.base.get(clean);
        }
        let (first, rest) = match clean.split_once('.') {
            Some((f, r)) => (f, Some(r)),
            None => (clean, None),
        };
        for (name, val) in self.locals.iter().rev() {
            if *name == first {
                if let ScopeValue::Borrowed(v) = val {
                    return match rest {
                        Some(r) => BladeContext::walk_value_path(v, r),
                        None => Some(v),
                    };
                }
                return None;
            }
        }
        self.base.get(clean)
    }
}

impl ValueLookup for RenderScope<'_> {
    fn lookup_val(&self, key: &str) -> Option<Cow<'_, Value>> {
        let clean = key.trim().trim_start_matches('$');
        if let Some(prop) = clean.strip_prefix("loop.") {
            if let Some(v) = self.resolve_loop_prop(prop) {
                return Some(Cow::Owned(v));
            }
        }
        if !self.locals.is_empty() {
            let (first, rest) = match clean.split_once('.') {
                Some((f, r)) => (f, Some(r)),
                None => (clean, None),
            };
            for (name, val) in self.locals.iter().rev() {
                if *name == first {
                    return match val {
                        ScopeValue::Borrowed(v) => match rest {
                            Some(r) => BladeContext::walk_value_path(v, r).map(Cow::Borrowed),
                            None => Some(Cow::Borrowed(v)),
                        },
                        ScopeValue::Index(i) if rest.is_none() => Some(Cow::Owned(json!(*i))),
                        ScopeValue::Key(k) if rest.is_none() => {
                            Some(Cow::Owned(Value::String((*k).to_string())))
                        }
                        ScopeValue::Owned(v) => match rest {
                            Some(r) => BladeContext::walk_value_path(v, r).map(Cow::Borrowed),
                            None => Some(Cow::Borrowed(v)),
                        },
                        _ => None,
                    };
                }
            }
        }
        self.base.get(clean).map(Cow::Borrowed)
    }
}

/// HTML escaping fast-path: langsung tulis `&str` tanpa alokasi jika tidak ada karakter spesial.
pub fn push_html_escaped(out: &mut String, input: &str) {
    if !input
        .bytes()
        .any(|b| matches!(b, b'&' | b'<' | b'>' | b'"' | b'\''))
    {
        out.push_str(input);
        return;
    }
    out.reserve(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
}

/// Validasi nama/path template agar bebas dari path traversal (`..`, null byte, atau absolute path).
pub fn validate_safe_template_path(raw: &str, span: Span) -> Result<(), BladeError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains('\0')
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || trimmed.contains("..")
        || (trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':')
    {
        return Err(BladeError::new(
            BladeErrorKind::InvalidTemplatePath,
            span,
            format!("Path template/script tidak aman ditolak: '{}'.", trimmed),
        )
        .with_hint(
            "Gunakan nama relatif di dalam direktori views/scripts tanpa `..` atau path absolut.",
        ));
    }
    Ok(())
}

/// Render source template string menggunakan pipeline V2 (Lexer -> Parser -> AST -> Renderer).
pub fn render_source_v2(
    engine: &BladeEngine,
    content: &str,
    context: &BladeContext,
) -> Result<String, BladeError> {
    render_source_with_options(engine, content, context, &EngineResolver(engine), RenderOptions::default())
}

/// Render source template string dengan resolver kustom dan [`RenderOptions`].
pub fn render_source_with_options<R: TemplateResolver + ?Sized>(
    engine: &BladeEngine,
    content: &str,
    context: &BladeContext,
    resolver: &R,
    options: RenderOptions<'_>,
) -> Result<String, BladeError> {
    let mut scope = RenderScope::new(context);
    render_source_with_depth(engine, content, &mut scope, 0, None, resolver, options)
}

/// Render template bernama menggunakan [`TemplateCache`] tanpa lex/parse ulang pada cache hit.
pub fn render_cached_v2(
    engine: &BladeEngine,
    template_name: &str,
    cache: &TemplateCache,
    context: &BladeContext,
) -> Result<String, BladeError> {
    render_cached_with_options(
        engine,
        template_name,
        cache,
        context,
        &EngineResolver(engine),
        RenderOptions::default(),
    )
}

/// Render template bernama menggunakan [`TemplateCache`], resolver kustom, dan [`RenderOptions`].
pub fn render_cached_with_options<R: TemplateResolver + ?Sized>(
    engine: &BladeEngine,
    template_name: &str,
    cache: &TemplateCache,
    context: &BladeContext,
    resolver: &R,
    options: RenderOptions<'_>,
) -> Result<String, BladeError> {
    let raw = resolver.resolve(template_name).ok_or_else(|| {
        BladeError::new(
            BladeErrorKind::TemplateNotFound,
            Span::new(0, 0, 1, 1),
            format!("Template '{}' tidak ditemukan.", template_name),
        )
        .with_template(template_name)
    })?;

    let resolve_dep = |dep: &str| -> Option<Cow<'_, str>> {
        if let Some(comp_name) = dep.strip_prefix("component:") {
            let clean = comp_name.replace('.', "/");
            let cands = [
                format!("components/{}.blade.rs", clean),
                format!("components/{}.blade.rs", clean.replace('-', "_")),
                format!("components/{}.blade.rs", clean.replace('-', "/")),
                format!("components/{}.html", clean),
                format!("{}.blade.rs", clean),
            ];
            return cands.iter().find_map(|c| resolver.resolve(c));
        }
        resolver.resolve(dep)
    };

    let (compiled, _lookup) = cache.get_or_compile_with_deps(
        template_name,
        &raw,
        0,
        |dep| resolve_dep(dep).map(|s| hash_source(&s)),
        resolve_dep,
    )?;

    let ast = compiled_to_ast(&compiled);
    let mut scope = RenderScope::new(context);
    if let Some((layout_name, layout_span)) = find_extends(&ast) {
        validate_safe_template_path(layout_name, layout_span)?;
        let mut child_sections = HashMap::new();
        collect_sections_and_stacks(engine, &ast, &mut scope, 0, &mut child_sections, resolver, options)?;
        if options.fragment.is_some() {
            // Fragment rendering: cari fragment di child template langsung jika ada
            let mut out = String::with_capacity(raw.len());
            render_nodes(engine, &ast.nodes, &mut scope, 0, Some(&child_sections), resolver, options, &mut out)?;
            if !out.is_empty() {
                return Ok(out);
            }
        }
        if let Some(parent) = resolver.resolve(layout_name) {
            return render_source_with_depth(
                engine,
                &parent,
                &mut scope,
                1,
                Some(&child_sections),
                resolver,
                options,
            );
        }
        return Err(BladeError::new(
            BladeErrorKind::TemplateNotFound,
            layout_span,
            format!("Layout '{}' tidak ditemukan.", layout_name),
        ));
    }

    let mut out = String::with_capacity(raw.len());
    render_nodes(engine, &ast.nodes, &mut scope, 0, None, resolver, options, &mut out)?;
    Ok(out)
}

fn compiled_to_ast<'a>(compiled: &'a CompiledTemplate) -> TemplateAst<'a> {
    TemplateAst {
        nodes: compiled_slice_to_ast(&compiled.nodes),
    }
}

fn compiled_slice_to_ast<'a>(nodes: &'a [CompiledNode]) -> Vec<Node<'a>> {
    nodes.iter().map(compiled_node_to_ast).collect()
}

fn compiled_node_to_ast<'a>(node: &'a CompiledNode) -> Node<'a> {
    let empty_span = Span::new(0, 0, 1, 1);
    match node {
        CompiledNode::Text(t) => Node::Text {
            text: t.as_str(),
            span: empty_span,
        },
        CompiledNode::Echo { expr, escaped } => Node::Echo {
            expr: expr.as_str(),
            escaped: *escaped,
            span: empty_span,
        },
        CompiledNode::If {
            branches,
            else_body,
        } => Node::If {
            branches: branches
                .iter()
                .map(|b| crate::ast::ConditionalBranch {
                    kind: b.kind,
                    condition: b.condition.as_deref(),
                    body: compiled_slice_to_ast(&b.body),
                    span: empty_span,
                })
                .collect(),
            else_body: else_body.as_deref().map(compiled_slice_to_ast),
            span: empty_span,
        },
        CompiledNode::ForEach {
            expr,
            body,
            empty_body,
        } => Node::ForEach {
            expr: expr.as_str(),
            body: compiled_slice_to_ast(body),
            empty_body: empty_body.as_deref().map(compiled_slice_to_ast),
            is_forelse: empty_body.is_some(),
            span: empty_span,
        },
        CompiledNode::For { expr, body } => Node::For {
            expr: expr.as_str(),
            body: compiled_slice_to_ast(body),
            span: empty_span,
        },
        CompiledNode::Switch {
            expr,
            cases,
            default_body,
        } => Node::Switch {
            expr: expr.as_str(),
            cases: cases
                .iter()
                .map(|c| crate::ast::SwitchCase {
                    value: c.value.as_str(),
                    body: compiled_slice_to_ast(&c.body),
                    span: empty_span,
                })
                .collect(),
            default_body: default_body.as_deref().map(compiled_slice_to_ast),
            span: empty_span,
        },
        CompiledNode::Section {
            name,
            inline_value,
            body,
        } => Node::Section {
            name: name.as_str(),
            inline_value: inline_value.as_deref(),
            body: compiled_slice_to_ast(body),
            span: empty_span,
        },
        CompiledNode::StackOp { kind, name, body } => Node::StackOp {
            kind: *kind,
            name: name.as_str(),
            body: compiled_slice_to_ast(body),
            span: empty_span,
        },
        CompiledNode::Once { span_start, body } => Node::Once {
            body: compiled_slice_to_ast(body),
            span: Span::new(*span_start, *span_start, 1, 1),
        },
        CompiledNode::ErrorBlock { field, body } => Node::ErrorBlock {
            field: field.as_str(),
            body: compiled_slice_to_ast(body),
            span: empty_span,
        },
        CompiledNode::Fragment { name, body, span } => Node::Fragment {
            name: name.as_str(),
            body: compiled_slice_to_ast(body),
            span: *span,
        },
        CompiledNode::InlineDirective { name, args, span } => Node::InlineDirective {
            name: name.as_str(),
            args: args.as_deref(),
            span: *span,
        },
        CompiledNode::Component {
            name,
            raw_attrs,
            slots,
            body,
            self_closing,
            span,
        } => Node::Component {
            name: name.as_str(),
            raw_attrs: raw_attrs.as_str(),
            slots: slots
                .iter()
                .map(|s| crate::ast::ComponentSlot {
                    name: s.name.as_str(),
                    body: compiled_slice_to_ast(&s.body),
                    span: empty_span,
                })
                .collect(),
            body: compiled_slice_to_ast(body),
            self_closing: *self_closing,
            span: *span,
        },
    }
}

/// Render template bernama dari `engine.templates` menggunakan pipeline V2.
pub fn render_named_v2(
    engine: &BladeEngine,
    template_name: &str,
    context: &BladeContext,
) -> Result<String, BladeError> {
    let raw = lookup_template(engine, template_name).ok_or_else(|| {
        BladeError::new(
            BladeErrorKind::TemplateNotFound,
            Span::new(0, 0, 1, 1),
            format!("Template '{}' tidak ditemukan.", template_name),
        )
        .with_template(template_name)
    })?;
    let mut scope = RenderScope::new(context);
    render_source_with_depth(
        engine,
        raw,
        &mut scope,
        0,
        None,
        &EngineResolver(engine),
        RenderOptions::default(),
    )
}

fn lookup_template<'a>(engine: &'a BladeEngine, template_name: &str) -> Option<&'a str> {
    let clean = template_name.replace('\\', "/");
    engine
        .templates
        .get(&clean)
        .or_else(|| {
            if !clean.ends_with(".blade.rs") && !clean.ends_with(".html") {
                let with_blade = format!("{}.blade.rs", clean.replace('.', "/"));
                engine.templates.get(&with_blade)
            } else {
                None
            }
        })
        .or_else(|| {
            let dotted = clean.replace('/', ".");
            engine.templates.get(&dotted)
        })
        .map(String::as_str)
}

fn render_source_with_depth<R: TemplateResolver + ?Sized>(
    engine: &BladeEngine,
    content: &str,
    scope: &mut RenderScope<'_>,
    depth: usize,
    sections: Option<&HashMap<String, String>>,
    resolver: &R,
    options: RenderOptions<'_>,
) -> Result<String, BladeError> {
    if depth > MAX_RENDER_DEPTH {
        return Err(BladeError::new(
            BladeErrorKind::RecursionLimitExceeded,
            Span::new(0, 0, 1, 1),
            "Batas rekursi template (> 25) terlampaui.",
        ));
    }

    let ast = parse(content)?;

    // Cek apakah template mewarisi layout (@extends)
    if let Some((layout_name, layout_span)) = find_extends(&ast) {
        validate_safe_template_path(layout_name, layout_span)?;
        let mut child_sections = HashMap::new();
        collect_sections_and_stacks(engine, &ast, scope, depth, &mut child_sections, resolver, options)?;
        if options.fragment.is_some() {
            let mut out = String::with_capacity(content.len());
            render_nodes(
                engine,
                &ast.nodes,
                scope,
                depth,
                Some(&child_sections),
                resolver,
                options,
                &mut out,
            )?;
            if !out.is_empty() {
                return Ok(out);
            }
        }
        if let Some(parent) = resolver.resolve(layout_name) {
            return render_source_with_depth(
                engine,
                &parent,
                scope,
                depth + 1,
                Some(&child_sections),
                resolver,
                options,
            );
        }
        return Err(BladeError::new(
            BladeErrorKind::TemplateNotFound,
            layout_span,
            format!("Layout '{}' tidak ditemukan.", layout_name),
        ));
    }

    let mut out = String::with_capacity(content.len());
    render_nodes(engine, &ast.nodes, scope, depth, sections, resolver, options, &mut out)?;
    Ok(out)
}

fn find_extends<'a>(ast: &TemplateAst<'a>) -> Option<(&'a str, Span)> {
    for node in &ast.nodes {
        if let Node::InlineDirective {
            name: "extends",
            args: Some(raw),
            span,
        } = node
        {
            return Some((strip_quotes(raw), *span));
        }
    }
    None
}

fn collect_sections_and_stacks<R: TemplateResolver + ?Sized>(
    engine: &BladeEngine,
    ast: &TemplateAst<'_>,
    scope: &mut RenderScope<'_>,
    depth: usize,
    sections: &mut HashMap<String, String>,
    resolver: &R,
    options: RenderOptions<'_>,
) -> Result<(), BladeError> {
    let sec_opts = RenderOptions {
        escape_html: options.escape_html,
        fragment: None,
    };
    for node in &ast.nodes {
        match node {
            Node::Section {
                name,
                inline_value,
                body,
                ..
            } => {
                if let Some(val) = inline_value {
                    sections.insert((*name).to_string(), (*val).to_string());
                } else {
                    let mut buf = String::new();
                    render_nodes(engine, body, scope, depth + 1, Some(sections), resolver, sec_opts, &mut buf)?;
                    sections.insert((*name).to_string(), buf);
                }
            }
            Node::StackOp {
                kind, name, body, ..
            } => {
                let mut buf = String::new();
                render_nodes(engine, body, scope, depth + 1, Some(sections), resolver, sec_opts, &mut buf)?;
                match kind {
                    StackOpKind::Push => scope.base.push_to_stack(name, buf),
                    StackOpKind::Prepend => scope.base.prepend_to_stack(name, buf),
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn render_echo(
    engine: &BladeEngine,
    expr: &str,
    escaped: bool,
    scope: &RenderScope<'_>,
    options: RenderOptions<'_>,
    out: &mut String,
) {
    let trimmed = expr.trim();
    let do_escape = escaped && options.escape_html;
    // Fast-path untuk variable lookup sederhana (tanpa filter, operator, atau pemanggilan fungsi)
    if !trimmed.is_empty()
        && !trimmed.contains('|')
        && !trimmed.contains('?')
        && !trimmed.contains('(')
        && !trimmed.contains('+')
        && !trimmed.contains('-')
        && !trimmed.contains('\'')
        && !trimmed.contains('"')
        && !trimmed.contains(" . ")
    {
        let clean = trimmed.trim_start_matches('$');
        if let Some(prop) = clean.strip_prefix("loop.") {
            if scope.write_loop_prop(prop, out) {
                return;
            }
        }
        if let Some(val) = scope.lookup_val(clean) {
            match val.as_ref() {
                Value::Object(map)
                    if map.len() == 1 && map.contains_key(crate::safe_html::SAFE_HTML_MARKER_KEY) =>
                {
                    if let Some(Value::String(s)) =
                        map.get(crate::safe_html::SAFE_HTML_MARKER_KEY)
                    {
                        if escaped && options.escape_html {
                            push_html_escaped(out, s);
                        } else {
                            out.push_str(s);
                        }
                    }
                }
                Value::String(s) => {
                    // Wave 3: `{!! expr !!}` tidak lagi mengizinkan bypass string mentah;
                    // hanya `SafeHtml` yang boleh keluar tanpa HTML-escaping.
                    push_html_escaped(out, s);
                }
                Value::Number(n) => {
                    let _ = write!(out, "{n}");
                }
                Value::Bool(b) => {
                    out.push_str(if *b { "true" } else { "false" });
                }
                Value::Null => {}
                other => {
                    let s = other.to_string();
                    push_html_escaped(out, &s);
                }
            }
            return;
        }
    }

    let val = engine.eval_expr_with_filters_lookup(trimmed, scope.base, scope);
    if !do_escape
        && (trimmed.contains("htmlspecialchars_decode") || trimmed.starts_with("SafeHtml::clean"))
    {
        let sanitized = crate::SafeHtml::clean(&val);
        out.push_str(sanitized.as_str());
    } else {
        push_html_escaped(out, &val);
    }
}

#[allow(clippy::too_many_arguments)]
fn render_nodes<R: TemplateResolver + ?Sized>(
    engine: &BladeEngine,
    nodes: &[Node<'_>],
    scope: &mut RenderScope<'_>,
    depth: usize,
    sections: Option<&HashMap<String, String>>,
    resolver: &R,
    options: RenderOptions<'_>,
    out: &mut String,
) -> Result<(), BladeError> {
    if depth > MAX_RENDER_DEPTH {
        return Err(BladeError::new(
            BladeErrorKind::RecursionLimitExceeded,
            Span::new(0, 0, 1, 1),
            "Batas rekursi template (> 25) terlampaui.",
        ));
    }

    let filtering_fragment = options.fragment.is_some();

    for node in nodes {
        match node {
            Node::Text { text, .. } => {
                if !filtering_fragment {
                    out.push_str(text);
                }
            }
            Node::Comment { .. } => {}
            Node::Echo { expr, escaped, .. } => {
                if !filtering_fragment {
                    render_echo(engine, expr, *escaped, scope, options, out);
                }
            }
            Node::Fragment { name, body, .. } => {
                if let Some(target) = options.fragment {
                    if *name == target {
                        let inner_opts = RenderOptions {
                            escape_html: options.escape_html,
                            fragment: None,
                        };
                        render_nodes(engine, body, scope, depth + 1, sections, resolver, inner_opts, out)?;
                    } else {
                        render_nodes(engine, body, scope, depth + 1, sections, resolver, options, out)?;
                    }
                } else {
                    render_nodes(engine, body, scope, depth + 1, sections, resolver, options, out)?;
                }
            }
            Node::If {
                branches,
                else_body,
                ..
            } => {
                let mut matched = false;
                for branch in branches {
                    if eval_conditional_branch(branch.kind, branch.condition, scope, sections) {
                        render_nodes(engine, &branch.body, scope, depth + 1, sections, resolver, options, out)?;
                        matched = true;
                        break;
                    }
                }
                if !matched && let Some(eb) = else_body {
                    render_nodes(engine, eb, scope, depth + 1, sections, resolver, options, out)?;
                }
            }
            Node::ForEach {
                expr,
                body,
                empty_body,
                ..
            } => {
                render_foreach(
                    engine,
                    expr,
                    body,
                    empty_body.as_deref(),
                    scope,
                    depth,
                    sections,
                    resolver,
                    options,
                    out,
                )?;
            }
            Node::For { expr, body, .. } => {
                render_for(engine, expr, body, scope, depth, sections, resolver, options, out)?;
            }
            Node::Switch {
                expr,
                cases,
                default_body,
                ..
            } => {
                let raw_target = scope.base.eval_val_with(scope, expr);
                let target = strip_quotes(&raw_target).to_string();
                let mut matched = false;
                for c in cases {
                    if target == c.value {
                        render_nodes(engine, &c.body, scope, depth + 1, sections, resolver, options, out)?;
                        matched = true;
                        break;
                    }
                }
                if !matched && let Some(db) = default_body {
                    render_nodes(engine, db, scope, depth + 1, sections, resolver, options, out)?;
                }
            }
            Node::Section {
                name,
                inline_value,
                body,
                ..
            } => {
                if inline_value.is_none() && (sections.is_none() || filtering_fragment) {
                    let _ = name;
                    render_nodes(engine, body, scope, depth + 1, sections, resolver, options, out)?;
                }
            }
            Node::StackOp {
                kind, name, body, ..
            } => {
                if !filtering_fragment {
                    let mut buf = String::new();
                    render_nodes(engine, body, scope, depth + 1, sections, resolver, options, &mut buf)?;
                    match kind {
                        StackOpKind::Push => scope.base.push_to_stack(name, buf),
                        StackOpKind::Prepend => scope.base.prepend_to_stack(name, buf),
                    }
                }
            }
            Node::Once { body, .. } => {
                if !filtering_fragment {
                    let key = format!("once_{}_{}", node_span_key(node), body.len());
                    if scope.base.check_and_mark_once(&key) {
                        render_nodes(engine, body, scope, depth + 1, sections, resolver, options, out)?;
                    }
                }
            }
            Node::ErrorBlock { field, body, .. } => {
                if let Some(msg) = scope.base.get_error(field) {
                    let saved = scope.locals.len();
                    scope.locals.push(("message", ScopeValue::Owned(Value::String(msg))));
                    let res = render_nodes(engine, body, scope, depth + 1, sections, resolver, options, out);
                    scope.locals.truncate(saved);
                    res?;
                }
            }
            Node::InlineDirective { name, args, span } => {
                if !filtering_fragment {
                    render_inline_directive(
                        engine,
                        name,
                        *args,
                        *span,
                        scope,
                        depth,
                        sections,
                        resolver,
                        options,
                        out,
                    )?;
                }
            }
            Node::Component {
                name,
                raw_attrs,
                slots,
                body,
                self_closing,
                span,
            } => {
                render_component(
                    engine,
                    name,
                    raw_attrs,
                    slots,
                    body,
                    *self_closing,
                    *span,
                    scope,
                    depth,
                    sections,
                    resolver,
                    options,
                    out,
                )?;
            }
        }
    }
    Ok(())
}

fn node_span_key(node: &Node<'_>) -> usize {
    match node {
        Node::Once { span, .. } => span.start,
        _ => 0,
    }
}

fn eval_conditional_branch(
    kind: ConditionalKind,
    condition: Option<&str>,
    scope: &RenderScope<'_>,
    sections: Option<&HashMap<String, String>>,
) -> bool {
    let cond = condition.unwrap_or("").trim();
    match kind {
        ConditionalKind::If | ConditionalKind::ElseIf => {
            if let Some(sec_name) = cond
                .strip_prefix("hasSection(")
                .and_then(|s| s.strip_suffix(')'))
            {
                let key = strip_quotes(sec_name);
                return sections.is_some_and(|m| m.contains_key(key));
            }
            scope.base.eval_truthy_with(scope, cond)
        }
        ConditionalKind::Unless => !scope.base.eval_truthy_with(scope, cond),
        ConditionalKind::Isset => {
            let var = cond.trim_start_matches('$');
            scope.lookup_val(var).is_some_and(|v| !v.is_null())
        }
        ConditionalKind::Empty => {
            let var = cond.trim_start_matches('$');
            match scope.lookup_val(var).as_deref() {
                None => true,
                Some(Value::Null) => true,
                Some(Value::String(s)) => s.is_empty(),
                Some(Value::Array(a)) => a.is_empty(),
                Some(Value::Object(o)) => o.is_empty(),
                _ => false,
            }
        }
        ConditionalKind::HasSection => {
            let key = strip_quotes(cond);
            sections.is_some_and(|m| m.contains_key(key))
        }
        ConditionalKind::Auth => scope.base.eval_truthy_with(scope, "auth"),
        ConditionalKind::Guest => scope.base.eval_truthy_with(scope, "guest"),
        ConditionalKind::Can => scope.base.check_user_can(strip_quotes(cond)),
        ConditionalKind::Cannot => !scope.base.check_user_can(strip_quotes(cond)),
        ConditionalKind::Role => scope.base.check_user_has_role(strip_quotes(cond)),
        ConditionalKind::Production => {
            std::env::var("APP_ENV").is_ok_and(|e| e.eq_ignore_ascii_case("production"))
        }
        ConditionalKind::Env => {
            let target = strip_quotes(cond);
            std::env::var("APP_ENV")
                .unwrap_or_else(|_| "local".to_string())
                .eq_ignore_ascii_case(target)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_foreach<'a, R: TemplateResolver + ?Sized>(
    engine: &BladeEngine,
    expr: &str,
    body: &[Node<'_>],
    empty_body: Option<&[Node<'_>]>,
    scope: &mut RenderScope<'a>,
    depth: usize,
    sections: Option<&HashMap<String, String>>,
    resolver: &R,
    options: RenderOptions<'_>,
    out: &mut String,
) -> Result<(), BladeError> {
    let Some(as_pos) = expr.find(" as ") else {
        return Ok(());
    };
    let coll_expr = expr[..as_pos].trim().trim_start_matches('$');
    let target = expr[as_pos + 4..].trim();
    let (key_var, item_var) = if let Some(arrow_pos) = target.find("=>") {
        (
            Some(target[..arrow_pos].trim().trim_start_matches('$')),
            target[arrow_pos + 2..].trim().trim_start_matches('$'),
        )
    } else {
        (None, target.trim_start_matches('$'))
    };

    // Borrow langsung dari base context atau owned jika dari local scope
    let borrowed: Option<*const Value> = scope.lookup_borrowed(coll_expr).map(|v| v as *const Value);
    let owned_coll: Option<Value> = if borrowed.is_none() {
        scope.lookup_val(coll_expr).map(|c| c.into_owned())
    } else {
        None
    };
    // Safety: borrowed pointer menunjuk ke `scope.base` (immutable) yang hidup selama `RenderScope`
    let coll_ref: Option<&'a Value> = match (borrowed, owned_coll.as_ref()) {
        (Some(ptr), _) => Some(unsafe { &*ptr }),
        (None, Some(v)) => {
            // Owned collection di-extend lifetime-nya hanya untuk loop ini melalui transmute-free slice/clone?
            // Jika owned_coll ada, kita simpan di stack frame ini dan gunakan raw pointer yang aman karena owned_coll hidup sampai akhir fungsi ini
            Some(unsafe { &*(v as *const Value) })
        }
        (None, None) => None,
    };

    match coll_ref {
        Some(Value::Array(items)) if !items.is_empty() => {
            let total = items.len();
            let loop_depth = depth + 1;
            let saved_locals = scope.locals.len();
            scope.loop_stack.push(LoopMeta {
                index: 0,
                count: total,
                depth: loop_depth,
            });
            let item_slot = scope.locals.len();
            scope.locals.push((
                unsafe { std::mem::transmute::<&str, &'a str>(item_var) },
                ScopeValue::Borrowed(&items[0]),
            ));
            let key_slot = key_var.map(|k| {
                let slot = scope.locals.len();
                scope.locals.push((
                    unsafe { std::mem::transmute::<&str, &'a str>(k) },
                    ScopeValue::Index(0),
                ));
                slot
            });

            let mut res = Ok(());
            for (idx, item) in items.iter().enumerate() {
                scope.locals[item_slot].1 = ScopeValue::Borrowed(item);
                if let Some(ks) = key_slot {
                    scope.locals[ks].1 = ScopeValue::Index(idx);
                }
                if let Some(meta) = scope.loop_stack.last_mut() {
                    meta.index = idx;
                }
                if let Err(e) = render_nodes(engine, body, scope, loop_depth, sections, resolver, options, out) {
                    res = Err(e);
                    break;
                }
            }

            scope.locals.truncate(saved_locals);
            scope.loop_stack.pop();
            res?;
        }
        Some(Value::Object(map)) if !map.is_empty() => {
            let total = map.len();
            let loop_depth = depth + 1;
            let saved_locals = scope.locals.len();
            scope.loop_stack.push(LoopMeta {
                index: 0,
                count: total,
                depth: loop_depth,
            });
            let item_slot = scope.locals.len();
            let first_val = map.values().next().unwrap();
            scope.locals.push((
                unsafe { std::mem::transmute::<&str, &'a str>(item_var) },
                ScopeValue::Borrowed(first_val),
            ));
            let key_slot = key_var.map(|k| {
                let slot = scope.locals.len();
                scope.locals.push((
                    unsafe { std::mem::transmute::<&str, &'a str>(k) },
                    ScopeValue::Key(""),
                ));
                slot
            });

            let mut res = Ok(());
            for (idx, (k, v)) in map.iter().enumerate() {
                scope.locals[item_slot].1 = ScopeValue::Borrowed(v);
                if let Some(ks) = key_slot {
                    scope.locals[ks].1 = ScopeValue::Key(unsafe { std::mem::transmute::<&str, &'a str>(k.as_str()) });
                }
                if let Some(meta) = scope.loop_stack.last_mut() {
                    meta.index = idx;
                }
                if let Err(e) = render_nodes(engine, body, scope, loop_depth, sections, resolver, options, out) {
                    res = Err(e);
                    break;
                }
            }

            scope.locals.truncate(saved_locals);
            scope.loop_stack.pop();
            res?;
        }
        _ => {
            if let Some(eb) = empty_body {
                render_nodes(engine, eb, scope, depth + 1, sections, resolver, options, out)?;
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn render_for<'a, R: TemplateResolver + ?Sized>(
    engine: &BladeEngine,
    expr: &str,
    body: &[Node<'_>],
    scope: &mut RenderScope<'a>,
    depth: usize,
    sections: Option<&HashMap<String, String>>,
    resolver: &R,
    options: RenderOptions<'_>,
    out: &mut String,
) -> Result<(), BladeError> {
    if let Some((left, right)) = expr.split_once(" in ") {
        let var = left.trim().trim_start_matches('$');
        if let Some((s_str, e_str)) = right.split_once("..") {
            let start: i64 = s_str.trim().parse().unwrap_or(0);
            let end: i64 = e_str.trim().parse().unwrap_or(0);
            if start < end {
                let saved = scope.locals.len();
                let slot = scope.locals.len();
                scope.locals.push((
                    unsafe { std::mem::transmute::<&str, &'a str>(var) },
                    ScopeValue::Owned(json!(start)),
                ));
                for i in start..end {
                    scope.locals[slot].1 = ScopeValue::Owned(json!(i));
                    if let Err(e) = render_nodes(engine, body, scope, depth + 1, sections, resolver, options, out) {
                        scope.locals.truncate(saved);
                        return Err(e);
                    }
                }
                scope.locals.truncate(saved);
            }
            return Ok(());
        }
    }

    let parts: Vec<&str> = expr.split(';').collect();
    if parts.len() == 3
        && let Some((lhs, rhs)) = parts[0].split_once('=')
    {
        let var = lhs.trim().trim_start_matches('$');
        let start: i64 = rhs.trim().parse().unwrap_or(0);
        if let Some((_, bound_str)) = parts[1].split_once('<') {
            let end: i64 = bound_str.trim().parse().unwrap_or(0);
            if start < end {
                let saved = scope.locals.len();
                let slot = scope.locals.len();
                scope.locals.push((
                    unsafe { std::mem::transmute::<&str, &'a str>(var) },
                    ScopeValue::Owned(json!(start)),
                ));
                for i in start..end {
                    scope.locals[slot].1 = ScopeValue::Owned(json!(i));
                    if let Err(e) = render_nodes(engine, body, scope, depth + 1, sections, resolver, options, out) {
                        scope.locals.truncate(saved);
                        return Err(e);
                    }
                }
                scope.locals.truncate(saved);
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn render_inline_directive<R: TemplateResolver + ?Sized>(
    engine: &BladeEngine,
    name: &str,
    args: Option<&str>,
    span: Span,
    scope: &mut RenderScope<'_>,
    depth: usize,
    sections: Option<&HashMap<String, String>>,
    resolver: &R,
    options: RenderOptions<'_>,
    out: &mut String,
) -> Result<(), BladeError> {
    let raw_args = args.unwrap_or("").trim();
    match name {
        "csrf" => {
            let tok = scope
                .lookup_val("csrf_token")
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default();
            out.push_str("<input type=\"hidden\" name=\"csrf_token\" value=\"");
            push_html_escaped(out, &tok);
            out.push_str("\">");
        }
        "method" => {
            let m = strip_quotes(raw_args);
            out.push_str("<input type=\"hidden\" name=\"_method\" value=\"");
            push_html_escaped(out, m);
            out.push_str("\">");
        }
        "yield" => {
            let parts = BladeContext::split_arguments(raw_args);
            if let Some(sec_arg) = parts.first() {
                let sec_name = strip_quotes(sec_arg);
                if let Some(val) = sections.and_then(|s| s.get(sec_name)) {
                    out.push_str(val);
                } else if let Some(def_arg) = parts.get(1) {
                    out.push_str(strip_quotes(def_arg));
                }
            }
        }
        "stack" => {
            let stack_name = strip_quotes(raw_args);
            out.push_str(&scope.base.get_stack(stack_name));
        }
        "include" | "includeIf" | "includeWhen" | "includeUnless" => {
            let parsed = BladeContext::split_arguments(raw_args);
            let (should_render, path_idx, data_idx) = match name {
                "includeWhen" if parsed.len() >= 2 => (scope.base.eval_truthy_with(scope, &parsed[0]), 1, 2),
                "includeUnless" if parsed.len() >= 2 => (!scope.base.eval_truthy_with(scope, &parsed[0]), 1, 2),
                _ => (true, 0, 1),
            };
            if should_render && let Some(path_raw) = parsed.get(path_idx) {
                let path = strip_quotes(path_raw);
                validate_safe_template_path(path, span)?;
                if let Some(tmpl) = resolver.resolve(path) {
                    if let Some(data_raw) = parsed.get(data_idx) {
                        let pairs = BladeContext::parse_blade_array(data_raw, scope.base);
                        if !pairs.is_empty() {
                            let mut sub_ctx = scope.base.clone();
                            for (k, v) in pairs {
                                sub_ctx.insert(&k, v);
                            }
                            let mut sub_scope = RenderScope::new(&sub_ctx);
                            let rendered = render_source_with_depth(
                                engine,
                                &tmpl,
                                &mut sub_scope,
                                depth + 1,
                                sections,
                                resolver,
                                options,
                            )?;
                            out.push_str(&rendered);
                            return Ok(());
                        }
                    }
                    let rendered = render_source_with_depth(
                        engine,
                        &tmpl,
                        scope,
                        depth + 1,
                        sections,
                        resolver,
                        options,
                    )?;
                    out.push_str(&rendered);
                } else if name == "include" {
                    out.push_str(&format!("<!-- Include '{}' not found -->", path));
                }
            }
        }
        "checked" | "selected" | "disabled" | "readonly" | "required" => {
            if scope.base.eval_truthy_with(scope, raw_args) {
                out.push_str(name);
            }
        }
        "class" => {
            let inner = raw_args
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or(raw_args);
            let mut active = Vec::new();
            for item in BladeContext::split_arguments(inner) {
                let item = item.trim();
                if item.is_empty() {
                    continue;
                }
                if let Some((lhs, rhs)) = item.split_once("=>") {
                    if scope.base.eval_truthy_with(scope, rhs.trim()) {
                        let c = strip_quotes(lhs);
                        if !c.is_empty() {
                            active.push(c.to_string());
                        }
                    }
                } else {
                    let c = strip_quotes(item);
                    if !c.is_empty() {
                        active.push(c.to_string());
                    }
                }
            }
            if !active.is_empty() {
                out.push_str("class=\"");
                push_html_escaped(out, &active.join(" "));
                out.push('"');
            }
        }
        "style" => {
            let inner = raw_args
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or(raw_args);
            let mut active = Vec::new();
            for item in BladeContext::split_arguments(inner) {
                let item = item.trim();
                if item.is_empty() {
                    continue;
                }
                if let Some((lhs, rhs)) = item.split_once("=>") {
                    if scope.base.eval_truthy_with(scope, rhs.trim()) {
                        let st = strip_quotes(lhs);
                        if !st.is_empty() {
                            active.push(st.to_string());
                        }
                    }
                } else {
                    let st = strip_quotes(item);
                    if !st.is_empty() {
                        active.push(st.to_string());
                    }
                }
            }
            if !active.is_empty() {
                out.push_str("style=\"");
                push_html_escaped(out, &active.join("; "));
                out.push('"');
            }
        }
        "vite" => {
            let items: Vec<String> = if raw_args.starts_with('[') && raw_args.ends_with(']') {
                BladeContext::split_arguments(&raw_args[1..raw_args.len() - 1])
            } else {
                vec![raw_args.to_string()]
            };
            let mut tags = Vec::new();
            for item in items {
                let path_raw = strip_quotes(&item);
                if path_raw.is_empty() {
                    continue;
                }
                let clean_path = if let Some(stripped) = path_raw.strip_prefix("resources/") {
                    format!("/{}", stripped)
                } else if path_raw.starts_with('/') {
                    path_raw.to_string()
                } else {
                    format!("/{}", path_raw)
                };
                if clean_path.ends_with(".css") {
                    tags.push(format!(r#"<link rel="stylesheet" href="{}">"#, clean_path));
                } else {
                    tags.push(format!(
                        r#"<script type="module" src="{}"></script>"#,
                        clean_path
                    ));
                }
            }
            out.push_str(&tags.join("\n"));
        }
        "json" => {
            let clean_var = raw_args.trim_start_matches('$');
            let json_str = scope
                .lookup_val(clean_var)
                .and_then(|v| serde_json::to_string(v.as_ref()).ok())
                .unwrap_or_else(|| "null".to_string());
            out.push_str(&json_str);
        }
        "dump" | "dd" => {
            let clean_var = raw_args.trim_start_matches('$');
            let json_str = if let Some(val) = scope.lookup_val(clean_var) {
                serde_json::to_string_pretty(val.as_ref()).unwrap_or_default()
            } else {
                format!("Variable '{}' not found", raw_args)
            };
            out.push_str("<pre style=\"background:#181825;color:#a6e3a1;padding:12px;border-radius:8px;font-family:monospace;font-size:12px;overflow-x:auto;\">");
            push_html_escaped(out, &json_str);
            out.push_str("</pre>");
        }
        #[cfg(feature = "wasm")]
        "wasm" => {
            let parts = BladeContext::split_arguments(raw_args);
            if parts.len() >= 2 {
                let plugin_name = strip_quotes(&parts[0]);
                let func_name = strip_quotes(&parts[1]);
                let arg = parts
                    .get(2)
                    .map(|m| scope.base.eval_val_with(scope, m))
                    .unwrap_or_default();
                match engine
                    .plugin_runner
                    .call_filter(plugin_name, func_name, &arg)
                {
                    Ok(res) => out.push_str(&res),
                    Err(e) => out.push_str(&format!("<!-- WASM error: {} -->", e)),
                }
            }
        }
        #[cfg(feature = "indonesian-script")]
        "eval_is" => {
            let parts = BladeContext::split_arguments(raw_args);
            if parts.len() >= 2 {
                let script_path = strip_quotes(&parts[0]);
                validate_safe_template_path(script_path, span)?;
                let func_name = strip_quotes(&parts[1]);
                let mut args_vec = Vec::new();
                for arg in parts.iter().skip(2) {
                    let evaled = scope.base.eval_val_with(scope, arg.trim());
                    if let Ok(num) = evaled.parse::<f64>() {
                        args_vec.push(json!(num));
                    } else if evaled == "true" {
                        args_vec.push(json!(true));
                    } else if evaled == "false" {
                        args_vec.push(json!(false));
                    } else {
                        args_vec.push(json!(evaled));
                    }
                }
                match engine
                    .plugin_runner
                    .eval_is_script(script_path, func_name, &args_vec)
                {
                    Ok(Value::String(s)) => out.push_str(&s),
                    Ok(Value::Number(n)) => {
                        if let Some(i) = n.as_i64() {
                            out.push_str(&i.to_string());
                        } else if let Some(f) = n.as_f64() {
                            if f.fract() == 0.0 {
                                out.push_str(&(f as i64).to_string());
                            } else {
                                out.push_str(&f.to_string());
                            }
                        } else {
                            out.push_str(&n.to_string());
                        }
                    }
                    Ok(Value::Bool(b)) => out.push_str(&b.to_string()),
                    Ok(Value::Null) => {}
                    Ok(other) => out.push_str(&other.to_string()),
                    Err(e) => out.push_str(&format!("<!-- Indonesian Script error: {} -->", e)),
                }
            }
        }
        #[cfg(feature = "indonesian-script")]
        "is" | "script" => {
            let script_name = strip_quotes(raw_args);
            validate_safe_template_path(script_name, span)?;
            let mut file_path = format!("resources/scripts/{}", script_name);
            if !file_path.ends_with(".is") {
                file_path.push_str(".is");
            }
            let source = fs::read_to_string(&file_path).unwrap_or_else(|_| {
                let alt = format!("resources/js/{}", script_name);
                let alt_is = if alt.ends_with(".is") {
                    alt
                } else {
                    format!("{}.is", alt)
                };
                fs::read_to_string(&alt_is).unwrap_or_else(|_| {
                    format!("// File script '.is' tidak ditemukan: {}", file_path)
                })
            });
            let compiled_js = indonesian_script::compile_is(&source);
            out.push_str("<script>\n");
            out.push_str(&compiled_js);
            out.push_str("\n</script>");
        }
        #[cfg(feature = "production-shield")]
        "productionShield" => {
            out.push_str(BladeEngine::production_shield_html());
        }
        _ => {
            if let Some(lock) = GLOBAL_DIRECTIVES.get()
                && let Ok(directives) = lock.read()
                && let Some(dir) = directives.get(name)
            {
                out.push_str(&(dir.handler)(raw_args, engine, scope.base));
                return Ok(());
            }
            out.push('@');
            out.push_str(name);
            if let Some(a) = args {
                out.push('(');
                out.push_str(a);
                out.push(')');
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn render_component<R: TemplateResolver + ?Sized>(
    engine: &BladeEngine,
    tag_name: &str,
    raw_attrs: &str,
    slots: &[crate::ast::ComponentSlot<'_>],
    body: &[Node<'_>],
    self_closing: bool,
    span: Span,
    scope: &mut RenderScope<'_>,
    depth: usize,
    sections: Option<&HashMap<String, String>>,
    resolver: &R,
    options: RenderOptions<'_>,
    out: &mut String,
) -> Result<(), BladeError> {
    validate_safe_template_path(tag_name, span)?;
    let clean_name = tag_name.replace('.', "/");
    let candidates = [
        format!("components/{}.blade.rs", clean_name),
        format!("components/{}.blade.rs", clean_name.replace('-', "_")),
        format!("components/{}.blade.rs", clean_name.replace('-', "/")),
        format!("components/{}.html", clean_name),
        format!("{}.blade.rs", clean_name),
    ];

    let comp_template = candidates
        .iter()
        .find_map(|c| resolver.resolve(c));

    if let Some(tmpl) = comp_template {
        let mut sub_ctx = scope.base.clone();
        for (bound, key, val) in parse_component_attrs(raw_attrs) {
            if bound {
                let clean_expr = val.trim_start_matches('$');
                if let Some(v) = scope.lookup_val(clean_expr) {
                    sub_ctx.insert(key, v.into_owned());
                } else {
                    sub_ctx.insert(key, scope.base.eval_val_with(scope, val));
                }
            } else {
                sub_ctx.insert(key, val);
            }
        }

        if !self_closing {
            for slot in slots {
                let mut slot_out = String::new();
                render_nodes(
                    engine,
                    &slot.body,
                    scope,
                    depth + 1,
                    sections,
                    resolver,
                    options,
                    &mut slot_out,
                )?;
                sub_ctx.insert(slot.name, slot_out);
            }
            let mut body_out = String::new();
            render_nodes(engine, body, scope, depth + 1, sections, resolver, options, &mut body_out)?;
            let trimmed = body_out.trim().to_string();
            sub_ctx.insert("slot", trimmed.clone());
            sub_ctx.insert("$slot", trimmed);
        }

        let mut sub_scope = RenderScope::new(&sub_ctx);
        let rendered = render_source_with_depth(
            engine,
            &tmpl,
            &mut sub_scope,
            depth + 1,
            sections,
            resolver,
            options,
        )?;
        out.push_str(&rendered);
    } else {
        out.push_str("<x-");
        out.push_str(tag_name);
        if !raw_attrs.is_empty() {
            out.push(' ');
            out.push_str(raw_attrs);
        }
        if self_closing {
            out.push_str("/>");
        } else {
            out.push('>');
            render_nodes(engine, body, scope, depth + 1, sections, resolver, options, out)?;
            out.push_str("</x-");
            out.push_str(tag_name);
            out.push('>');
        }
    }
    Ok(())
}

fn parse_component_attrs(raw: &str) -> Vec<(bool, &str, &str)> {
    let mut out = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let bound = bytes[i] == b':';
        if bound {
            i += 1;
        }
        let key_start = i;
        while i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'.' | b'-'))
        {
            i += 1;
        }
        let key = &raw[key_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let val_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                let val = &raw[val_start..i];
                if i < bytes.len() {
                    i += 1;
                }
                if !key.is_empty() {
                    out.push((bound, key, val));
                }
            }
        }
    }
    out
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_v2_parity_echo_escaping_and_filters() {
        let engine = BladeEngine::empty();
        let mut ctx = BladeContext::new();
        ctx.insert("title", "<script>alert(1)</script>");
        ctx.insert_raw("raw_html", crate::SafeHtml::trust_raw_unchecked("<strong>Aman</strong>"));
        ctx.insert("plain_untrusted", "<script>xss()</script>");
        ctx.insert("price", 150000);
        ctx.insert("slug_src", "Pakem Blade V2");

        let tmpl = "<h1>{{ $title }}</h1><div>{!! $raw_html !!}</div><span>{!! $plain_untrusted !!}</span><p>{{ $price | rupiah }} - {{ $slug_src | slug | uppercase }}</p>";
        let old_out = engine.render_string(tmpl, &ctx);
        let new_out = engine.render_string_v2(tmpl, &ctx).expect("v2 render");
        assert_eq!(new_out, old_out);
        assert!(new_out.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(new_out.contains("<strong>Aman</strong>"));
        assert!(new_out.contains("<span>&lt;script&gt;xss()&lt;/script&gt;</span>"));
    }

    #[test]
    fn test_v2_parity_nested_conditionals_and_loops() {
        let engine = BladeEngine::empty();
        let mut ctx = BladeContext::new();
        ctx.insert(
            "users",
            json!([
                {"name": "Ani", "active": true},
                {"name": "Budi", "active": false}
            ]),
        );

        let tmpl = "@foreach($users as $u)@if($u.active)[{{ $loop.iteration }}:{{ $u.name }}]@else[off:{{ $u.name }}]@endif@endforeach";
        let old_out = engine.render_string(tmpl, &ctx);
        let new_out = engine.render_string_v2(tmpl, &ctx).expect("v2 loop");
        assert_eq!(new_out, old_out);
        assert_eq!(new_out, "[1:Ani][off:Budi]");
    }

    #[test]
    fn test_v2_parity_inheritance_include_and_components() {
        let mut engine = BladeEngine::empty();
        engine.templates.insert(
            "layouts/app.blade.rs".to_string(),
            "<title>@yield('title', 'Default')</title><main>@yield('content')</main>".to_string(),
        );
        engine.templates.insert(
            "partials/badge.blade.rs".to_string(),
            "<span>{{ $label }}</span>".to_string(),
        );
        engine.templates.insert(
            "components/card.blade.rs".to_string(),
            "<section><header>{{ $header }}</header><p>{{ $slot }}</p></section>".to_string(),
        );
        engine.templates.insert(
            "home.blade.rs".to_string(),
            "@extends('layouts.app')@section('title', 'Beranda')@section('content')@include('partials.badge', ['label' => 'Baru'])<x-card><x-slot:header>H</x-slot>Isi</x-card>@endsection".to_string(),
        );

        let ctx = BladeContext::new();
        let old_out = engine.render("home", &ctx);
        let new_out = engine.render_v2("home", &ctx).expect("v2 home");
        assert_eq!(new_out, old_out);
        assert_eq!(
            new_out,
            "<title>Beranda</title><main><span>Baru</span><section><header>H</header><p>Isi</p></section></main>"
        );
    }

    #[test]
    fn test_v2_rejects_path_traversal_on_include_and_is() {
        let engine = BladeEngine::empty();
        let ctx = BladeContext::new();

        let err_inc = engine
            .render_string_v2("@include('../../../etc/passwd')", &ctx)
            .unwrap_err();
        assert_eq!(err_inc.kind, BladeErrorKind::InvalidTemplatePath);

        #[cfg(feature = "indonesian-script")]
        {
            let err_is = engine
                .render_string_v2("@is('../../secret')", &ctx)
                .unwrap_err();
            assert_eq!(err_is.kind, BladeErrorKind::InvalidTemplatePath);
        }
    }

    #[test]
    fn test_v2_render_cached_hit_and_invalidation() {
        use crate::cache::{CacheMode, TemplateCache};

        let mut engine = BladeEngine::empty();
        engine.templates.insert(
            "greet.blade.rs".to_string(),
            "<p>Halo {{ $name }}</p>".to_string(),
        );

        let cache = TemplateCache::new(CacheMode::Development);
        let mut ctx = BladeContext::new();
        ctx.insert("name", "Pekalongan");

        let r1 = engine.render_cached_v2("greet", &cache, &ctx).unwrap();
        let r2 = engine.render_cached_v2("greet", &cache, &ctx).unwrap();
        assert_eq!(r1, "<p>Halo Pekalongan</p>");
        assert_eq!(r2, r1);
        assert_eq!(cache.stats().misses, 1);
        assert_eq!(cache.stats().hits, 1);

        // Ubah template source -> otomatis terinvalidasi di Development mode
        engine.templates.insert(
            "greet.blade.rs".to_string(),
            "<b>Hai {{ $name }}</b>".to_string(),
        );
        let r3 = engine.render_cached_v2("greet", &cache, &ctx).unwrap();
        assert_eq!(r3, "<b>Hai Pekalongan</b>");
        assert_eq!(cache.stats().misses, 2);
    }

    #[test]
    fn test_v2_phase6_advanced_constructs_parity() {
        crate::register_global_directive("pakem_badge", |arg, _, ctx| {
            let v = ctx.eval_val(arg);
            format!("<span class=\"badge\">{}</span>", v)
        });

        let mut engine = BladeEngine::empty();
        engine.templates.insert(
            "layouts/master.blade.rs".to_string(),
            "@hasSection('head')@yield('head')@endif<main>@yield('body')</main>@stack('scripts')"
                .to_string(),
        );
        engine.templates.insert(
            "partials/item.blade.rs".to_string(),
            "<li>{{ $label }}</li>".to_string(),
        );
        engine.templates.insert(
            "components/panel.blade.rs".to_string(),
            "<div @class(['panel', 'active' => $is_active])><h3>{{ $header }}</h3><div>{{ $slot }}</div><footer>{{ $footer }}</footer></div>".to_string(),
        );
        engine.templates.insert(
            "page.blade.rs".to_string(),
            "@extends('layouts.master')@section('head')@vite('resources/app.css')@endsection@section('body')<ul>@includeWhen($show, 'partials.item', ['label' => 'Satu'])</ul><x-panel :is_active=\"$active\"><x-slot:header>Judul</x-slot>Konten<x-slot name=\"footer\">Kaki</x-slot></x-panel>@pakem_badge('v2')@endsection@push('scripts')<script src=\"/a.js\"></script>@endpush".to_string(),
        );

        let mut ctx = BladeContext::new();
        ctx.insert("show", true);
        ctx.insert("active", true);

        let out = engine.render_v2("page", &ctx).expect("phase 6 v2 render");
        assert!(out.contains(r#"<link rel="stylesheet" href="/app.css">"#));
        assert!(out.contains("<ul><li>Satu</li></ul>"));
        assert!(out.contains(
            r#"<div class="panel active"><h3>Judul</h3><div>Konten</div><footer>Kaki</footer></div>"#
        ));
        assert!(out.contains(r#"<span class="badge">v2</span>"#));
        assert!(out.contains(r#"<script src="/a.js"></script>"#));
    }
}
