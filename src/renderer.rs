//! Pakem Blade Compiler V2 — AST Renderer (Phase 4)
//!
//! Mengevaluasi [`TemplateAst`] menjadi HTML dengan tetap mempertahankan semantik
//! ekspresi, escaping default, dan API publik [`BladeEngine`] / [`BladeContext`].
//! Engine regex lama tetap dipertahankan selama fase migrasi untuk uji paritas.

use crate::ast::{ConditionalKind, Node, StackOpKind, TemplateAst};
use crate::cache::{CompiledNode, CompiledTemplate, TemplateCache, hash_source};
use crate::lexer::{BladeError, BladeErrorKind, Span};
use crate::parser::parse;
use crate::{BladeContext, BladeEngine, GLOBAL_DIRECTIVES};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;

const MAX_RENDER_DEPTH: usize = 25;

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
    render_source_with_depth(engine, content, context, 0, None)
}

/// Render template bernama menggunakan [`TemplateCache`] tanpa lex/parse ulang pada cache hit.
pub fn render_cached_v2(
    engine: &BladeEngine,
    template_name: &str,
    cache: &TemplateCache,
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

    let (compiled, _lookup) = cache.get_or_compile(template_name, raw, 0, |dep| {
        if let Some(comp_name) = dep.strip_prefix("component:") {
            let clean = comp_name.replace('.', "/");
            let cands = [
                format!("components/{}.blade.rs", clean),
                format!("components/{}.blade.rs", clean.replace('-', "_")),
                format!("components/{}.blade.rs", clean.replace('-', "/")),
                format!("components/{}.html", clean),
                format!("{}.blade.rs", clean),
            ];
            return cands
                .iter()
                .find_map(|c| engine.templates.get(c))
                .map(|s| hash_source(s));
        }
        lookup_template(engine, dep).map(hash_source)
    })?;

    let ast = compiled_to_ast(&compiled);
    if let Some((layout_name, layout_span)) = find_extends(&ast) {
        validate_safe_template_path(layout_name, layout_span)?;
        let mut child_sections = HashMap::new();
        collect_sections_and_stacks(engine, &ast, context, 0, &mut child_sections)?;
        if let Some(parent) = lookup_template(engine, layout_name) {
            return render_source_with_depth(engine, parent, context, 1, Some(&child_sections));
        }
        return Err(BladeError::new(
            BladeErrorKind::TemplateNotFound,
            layout_span,
            format!("Layout '{}' tidak ditemukan.", layout_name),
        ));
    }

    let mut out = String::with_capacity(raw.len());
    render_nodes(engine, &ast.nodes, context, 0, None, &mut out)?;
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
    render_source_with_depth(engine, raw, context, 0, None)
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

fn render_source_with_depth(
    engine: &BladeEngine,
    content: &str,
    context: &BladeContext,
    depth: usize,
    sections: Option<&HashMap<String, String>>,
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
        collect_sections_and_stacks(engine, &ast, context, depth, &mut child_sections)?;
        if let Some(parent) = lookup_template(engine, layout_name) {
            return render_source_with_depth(
                engine,
                parent,
                context,
                depth + 1,
                Some(&child_sections),
            );
        }
        return Err(BladeError::new(
            BladeErrorKind::TemplateNotFound,
            layout_span,
            format!("Layout '{}' tidak ditemukan.", layout_name),
        ));
    }

    let mut out = String::with_capacity(content.len());
    render_nodes(engine, &ast.nodes, context, depth, sections, &mut out)?;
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

fn collect_sections_and_stacks(
    engine: &BladeEngine,
    ast: &TemplateAst<'_>,
    context: &BladeContext,
    depth: usize,
    sections: &mut HashMap<String, String>,
) -> Result<(), BladeError> {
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
                    render_nodes(engine, body, context, depth + 1, Some(sections), &mut buf)?;
                    sections.insert((*name).to_string(), buf);
                }
            }
            Node::StackOp {
                kind, name, body, ..
            } => {
                let mut buf = String::new();
                render_nodes(engine, body, context, depth + 1, Some(sections), &mut buf)?;
                match kind {
                    StackOpKind::Push => context.push_to_stack(name, buf),
                    StackOpKind::Prepend => context.prepend_to_stack(name, buf),
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn render_nodes(
    engine: &BladeEngine,
    nodes: &[Node<'_>],
    context: &BladeContext,
    depth: usize,
    sections: Option<&HashMap<String, String>>,
    out: &mut String,
) -> Result<(), BladeError> {
    if depth > MAX_RENDER_DEPTH {
        return Err(BladeError::new(
            BladeErrorKind::RecursionLimitExceeded,
            Span::new(0, 0, 1, 1),
            "Batas rekursi template (> 25) terlampaui.",
        ));
    }

    for node in nodes {
        match node {
            Node::Text { text, .. } => out.push_str(text),
            Node::Comment { .. } => {}
            Node::Echo { expr, escaped, .. } => {
                let val = engine.eval_expr_with_filters(expr, context);
                if *escaped {
                    push_html_escaped(out, &val);
                } else {
                    out.push_str(&val);
                }
            }
            Node::If {
                branches,
                else_body,
                ..
            } => {
                let mut matched = false;
                for branch in branches {
                    if eval_conditional_branch(branch.kind, branch.condition, context, sections) {
                        render_nodes(engine, &branch.body, context, depth + 1, sections, out)?;
                        matched = true;
                        break;
                    }
                }
                if !matched && let Some(eb) = else_body {
                    render_nodes(engine, eb, context, depth + 1, sections, out)?;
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
                    context,
                    depth,
                    sections,
                    out,
                )?;
            }
            Node::For { expr, body, .. } => {
                render_for(engine, expr, body, context, depth, sections, out)?;
            }
            Node::Switch {
                expr,
                cases,
                default_body,
                ..
            } => {
                let target = strip_quotes(&context.eval_val(expr)).to_string();
                let mut matched = false;
                for c in cases {
                    if target == c.value {
                        render_nodes(engine, &c.body, context, depth + 1, sections, out)?;
                        matched = true;
                        break;
                    }
                }
                if !matched && let Some(db) = default_body {
                    render_nodes(engine, db, context, depth + 1, sections, out)?;
                }
            }
            Node::Section {
                name,
                inline_value,
                body,
                ..
            } => {
                if inline_value.is_none() && sections.is_none() {
                    let _ = name;
                    render_nodes(engine, body, context, depth + 1, sections, out)?;
                }
            }
            Node::StackOp {
                kind, name, body, ..
            } => {
                let mut buf = String::new();
                render_nodes(engine, body, context, depth + 1, sections, &mut buf)?;
                match kind {
                    StackOpKind::Push => context.push_to_stack(name, buf),
                    StackOpKind::Prepend => context.prepend_to_stack(name, buf),
                }
            }
            Node::Once { body, .. } => {
                let key = format!("once_{}_{}", node_span_key(node), body.len());
                if context.check_and_mark_once(&key) {
                    render_nodes(engine, body, context, depth + 1, sections, out)?;
                }
            }
            Node::ErrorBlock { field, body, .. } => {
                if let Some(msg) = context.get_error(field) {
                    let mut err_ctx = context.clone();
                    err_ctx.insert("message", msg);
                    render_nodes(engine, body, &err_ctx, depth + 1, sections, out)?;
                }
            }
            Node::InlineDirective { name, args, span } => {
                render_inline_directive(engine, name, *args, *span, context, depth, sections, out)?;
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
                    context,
                    depth,
                    sections,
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
    context: &BladeContext,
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
            context.eval_truthy(cond)
        }
        ConditionalKind::Unless => !context.eval_truthy(cond),
        ConditionalKind::Isset => {
            let var = cond.trim_start_matches('$');
            context.get(var).is_some_and(|v| !v.is_null())
        }
        ConditionalKind::Empty => {
            let var = cond.trim_start_matches('$');
            match context.get(var) {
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
        ConditionalKind::Auth => context.eval_truthy("auth"),
        ConditionalKind::Guest => context.eval_truthy("guest"),
        ConditionalKind::Can => context.check_user_can(strip_quotes(cond)),
        ConditionalKind::Cannot => !context.check_user_can(strip_quotes(cond)),
        ConditionalKind::Role => context.check_user_has_role(strip_quotes(cond)),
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
fn render_foreach(
    engine: &BladeEngine,
    expr: &str,
    body: &[Node<'_>],
    empty_body: Option<&[Node<'_>]>,
    context: &BladeContext,
    depth: usize,
    sections: Option<&HashMap<String, String>>,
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

    match context.get(coll_expr) {
        Some(Value::Array(items)) if !items.is_empty() => {
            let total = items.len();
            let mut iter_ctx = context.clone();
            let loop_depth = depth + 1;
            for (idx, item) in items.iter().enumerate() {
                iter_ctx.insert_val(item_var, item.clone());
                if let Some(k) = key_var {
                    iter_ctx.insert_val(k, json!(idx));
                }
                iter_ctx.insert_val(
                    "loop",
                    json!({
                        "index": idx,
                        "iteration": idx + 1,
                        "remaining": total - (idx + 1),
                        "count": total,
                        "first": idx == 0,
                        "last": idx == total - 1,
                        "even": (idx + 1) % 2 == 0,
                        "odd": (idx + 1) % 2 != 0,
                        "depth": loop_depth,
                    }),
                );
                render_nodes(engine, body, &iter_ctx, loop_depth, sections, out)?;
            }
        }
        Some(Value::Object(map)) if !map.is_empty() => {
            let total = map.len();
            let mut iter_ctx = context.clone();
            let loop_depth = depth + 1;
            for (idx, (k, v)) in map.iter().enumerate() {
                iter_ctx.insert_val(item_var, v.clone());
                if let Some(kv) = key_var {
                    iter_ctx.insert_val(kv, json!(k));
                }
                iter_ctx.insert_val(
                    "loop",
                    json!({
                        "index": idx,
                        "iteration": idx + 1,
                        "remaining": total - (idx + 1),
                        "count": total,
                        "first": idx == 0,
                        "last": idx == total - 1,
                        "even": (idx + 1) % 2 == 0,
                        "odd": (idx + 1) % 2 != 0,
                        "depth": loop_depth,
                    }),
                );
                render_nodes(engine, body, &iter_ctx, loop_depth, sections, out)?;
            }
        }
        _ => {
            if let Some(eb) = empty_body {
                render_nodes(engine, eb, context, depth + 1, sections, out)?;
            }
        }
    }
    Ok(())
}

fn render_for(
    engine: &BladeEngine,
    expr: &str,
    body: &[Node<'_>],
    context: &BladeContext,
    depth: usize,
    sections: Option<&HashMap<String, String>>,
    out: &mut String,
) -> Result<(), BladeError> {
    if let Some((left, right)) = expr.split_once(" in ") {
        let var = left.trim().trim_start_matches('$');
        if let Some((s_str, e_str)) = right.split_once("..") {
            let start: i64 = s_str.trim().parse().unwrap_or(0);
            let end: i64 = e_str.trim().parse().unwrap_or(0);
            if start < end {
                let mut iter_ctx = context.clone();
                for i in start..end {
                    iter_ctx.insert_val(var, json!(i));
                    render_nodes(engine, body, &iter_ctx, depth + 1, sections, out)?;
                }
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
                let mut iter_ctx = context.clone();
                for i in start..end {
                    iter_ctx.insert_val(var, json!(i));
                    render_nodes(engine, body, &iter_ctx, depth + 1, sections, out)?;
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn render_inline_directive(
    engine: &BladeEngine,
    name: &str,
    args: Option<&str>,
    span: Span,
    context: &BladeContext,
    depth: usize,
    sections: Option<&HashMap<String, String>>,
    out: &mut String,
) -> Result<(), BladeError> {
    let raw_args = args.unwrap_or("").trim();
    match name {
        "csrf" => {
            let tok = context
                .get("csrf_token")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            out.push_str("<input type=\"hidden\" name=\"csrf_token\" value=\"");
            push_html_escaped(out, tok);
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
            out.push_str(&context.get_stack(stack_name));
        }
        "include" | "includeIf" | "includeWhen" | "includeUnless" => {
            let parsed = BladeContext::split_arguments(raw_args);
            let (should_render, path_idx, data_idx) = match name {
                "includeWhen" if parsed.len() >= 2 => (context.eval_truthy(&parsed[0]), 1, 2),
                "includeUnless" if parsed.len() >= 2 => (!context.eval_truthy(&parsed[0]), 1, 2),
                _ => (true, 0, 1),
            };
            if should_render && let Some(path_raw) = parsed.get(path_idx) {
                let path = strip_quotes(path_raw);
                validate_safe_template_path(path, span)?;
                if let Some(tmpl) = lookup_template(engine, path) {
                    let mut sub_ctx = context.clone();
                    if let Some(data_raw) = parsed.get(data_idx) {
                        for (k, v) in BladeContext::parse_blade_array(data_raw, context) {
                            sub_ctx.insert(&k, v);
                        }
                    }
                    let rendered =
                        render_source_with_depth(engine, tmpl, &sub_ctx, depth + 1, sections)?;
                    out.push_str(&rendered);
                } else if name == "include" {
                    out.push_str(&format!("<!-- Include '{}' not found -->", path));
                }
            }
        }
        "checked" | "selected" | "disabled" | "readonly" | "required" => {
            if context.eval_truthy(raw_args) {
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
                    if context.eval_truthy(rhs.trim()) {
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
                    if context.eval_truthy(rhs.trim()) {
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
            let json_str = context
                .get(clean_var)
                .and_then(|v| serde_json::to_string(v).ok())
                .unwrap_or_else(|| "null".to_string());
            out.push_str(&json_str);
        }
        "dump" | "dd" => {
            let clean_var = raw_args.trim_start_matches('$');
            let json_str = if let Some(val) = context.get(clean_var) {
                serde_json::to_string_pretty(val).unwrap_or_default()
            } else {
                format!("Variable '{}' not found", raw_args)
            };
            out.push_str("<pre style=\"background:#181825;color:#a6e3a1;padding:12px;border-radius:8px;font-family:monospace;font-size:12px;overflow-x:auto;\">");
            push_html_escaped(out, &json_str);
            out.push_str("</pre>");
        }
        "wasm" => {
            let parts = BladeContext::split_arguments(raw_args);
            if parts.len() >= 2 {
                let plugin_name = strip_quotes(&parts[0]);
                let func_name = strip_quotes(&parts[1]);
                let arg = parts
                    .get(2)
                    .map(|m| context.eval_val(m))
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
        "eval_is" => {
            let parts = BladeContext::split_arguments(raw_args);
            if parts.len() >= 2 {
                let script_path = strip_quotes(&parts[0]);
                validate_safe_template_path(script_path, span)?;
                let func_name = strip_quotes(&parts[1]);
                let mut args_vec = Vec::new();
                for arg in parts.iter().skip(2) {
                    let evaled = context.eval_val(arg.trim());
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
        "productionShield" => {
            out.push_str(BladeEngine::production_shield_html());
        }
        _ => {
            if let Some(lock) = GLOBAL_DIRECTIVES.get()
                && let Ok(directives) = lock.read()
                && let Some(dir) = directives.get(name)
            {
                out.push_str(&(dir.handler)(raw_args, engine, context));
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
fn render_component(
    engine: &BladeEngine,
    tag_name: &str,
    raw_attrs: &str,
    slots: &[crate::ast::ComponentSlot<'_>],
    body: &[Node<'_>],
    self_closing: bool,
    span: Span,
    context: &BladeContext,
    depth: usize,
    sections: Option<&HashMap<String, String>>,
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
        .find_map(|c| engine.templates.get(c).map(String::as_str));

    if let Some(tmpl) = comp_template {
        let mut sub_ctx = context.clone();
        for (bound, key, val) in parse_component_attrs(raw_attrs) {
            if bound {
                let clean_expr = val.trim_start_matches('$');
                if let Some(v) = context.get(clean_expr) {
                    sub_ctx.insert(key, v.clone());
                } else {
                    sub_ctx.insert(key, context.eval_val(val));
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
                    context,
                    depth + 1,
                    sections,
                    &mut slot_out,
                )?;
                sub_ctx.insert(slot.name, slot_out);
            }
            let mut body_out = String::new();
            render_nodes(engine, body, context, depth + 1, sections, &mut body_out)?;
            let trimmed = body_out.trim().to_string();
            sub_ctx.insert("slot", trimmed.clone());
            sub_ctx.insert("$slot", trimmed);
        }

        let rendered = render_source_with_depth(engine, tmpl, &sub_ctx, depth + 1, sections)?;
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
            render_nodes(engine, body, context, depth + 1, sections, out)?;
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
        ctx.insert("raw_html", "<strong>Aman</strong>");
        ctx.insert("price", 150000);
        ctx.insert("slug_src", "Pakem Blade V2");

        let tmpl = "<h1>{{ $title }}</h1><div>{!! $raw_html !!}</div><p>{{ $price | rupiah }} - {{ $slug_src | slug | uppercase }}</p>";
        let old_out = engine.render_string(tmpl, &ctx);
        let new_out = engine.render_string_v2(tmpl, &ctx).expect("v2 render");
        assert_eq!(new_out, old_out);
        assert!(new_out.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(new_out.contains("<strong>Aman</strong>"));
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

        let err_is = engine
            .render_string_v2("@is('../../secret')", &ctx)
            .unwrap_err();
        assert_eq!(err_is.kind, BladeErrorKind::InvalidTemplatePath);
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
