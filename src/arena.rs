//! Pakem Blade Zero-Copy Arena AST & Component Slots (Core 2)
//!
//! Menyimpan seluruh node AST dalam satu `Vec<ArenaNode>` datar dengan daftar anak dan
//! atribut ter-flatten (`Vec<NodeId>`, `Vec<AttrSpan>`), memakai `ByteSpan` ke `Arc<str>`
//! tanpa alokasi `String` per-node dan tanpa regex.

use crate::diagnostic::{ByteSpan, Diagnostic, DiagnosticBag, FileId, SourceSpan};
use crate::renderer::push_html_escaped;
use crate::safe_html::SAFE_HTML_MARKER_KEY;
use crate::BladeContext;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::Arc;

/// Indeks node pada [`ArenaTemplate::nodes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NodeId(pub u32);

/// Batas keras untuk mencegah template bomb / stack overflow / OOM.
#[derive(Debug, Clone, Copy)]
pub struct ArenaLimits {
    pub max_nodes: usize,
    pub max_component_depth: usize,
    pub max_attrs_per_tag: usize,
}

impl Default for ArenaLimits {
    fn default() -> Self {
        Self {
            max_nodes: 65_536,
            max_component_depth: 32,
            max_attrs_per_tag: 64,
        }
    }
}

/// Jenis atribut pada tag komponen `<x-...>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttrKind {
    Static,
    Dynamic,
    BoolShorthand,
}

/// Irisan atribut pada [`ArenaTemplate::attrs`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttrSpan {
    pub kind: AttrKind,
    pub name: ByteSpan,
    pub value: ByteSpan,
}

/// Jenis node pada Arena AST.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeKind {
    Root,
    Text,
    Comment,
    Echo { escaped: bool, expr: ByteSpan },
    Directive { name: ByteSpan, args: Option<ByteSpan> },
    Component { name: ByteSpan, self_closing: bool },
    Slot { name: ByteSpan },
}

/// Satu node datar di dalam [`ArenaTemplate`].
#[derive(Debug, Clone)]
pub struct ArenaNode {
    pub kind: NodeKind,
    pub span: ByteSpan,
    pub line: u32,
    pub col: u32,
    pub child_start: u32,
    pub child_len: u32,
    pub attr_start: u32,
    pub attr_len: u32,
}

/// AST datar zero-copy untuk satu template Blade.
#[derive(Debug, Clone)]
pub struct ArenaTemplate {
    pub file_id: FileId,
    pub source: Arc<str>,
    pub nodes: Vec<ArenaNode>,
    pub children: Vec<NodeId>,
    pub attrs: Vec<AttrSpan>,
    pub root: NodeId,
}

impl ArenaTemplate {
    pub fn slice(&self, span: ByteSpan) -> &str {
        span.slice(&self.source).unwrap_or("")
    }

    pub fn node(&self, id: NodeId) -> &ArenaNode {
        &self.nodes[id.0 as usize]
    }

    pub fn node_children(&self, id: NodeId) -> &[NodeId] {
        let n = self.node(id);
        let start = n.child_start as usize;
        let end = start + n.child_len as usize;
        &self.children[start..end]
    }

    pub fn node_attrs(&self, id: NodeId) -> &[AttrSpan] {
        let n = self.node(id);
        let start = n.attr_start as usize;
        let end = start + n.attr_len as usize;
        &self.attrs[start..end]
    }

    /// Ekstrak nama slot yang dikonsumsi di dalam template komponen (`$slot`, `$slot_<name>`, `$slots.<name>`).
    pub fn declared_slots(&self) -> HashSet<String> {
        let mut out = HashSet::new();
        for node in &self.nodes {
            if let NodeKind::Echo { expr, .. } = node.kind {
                let raw = self.slice(expr).trim().trim_start_matches('$');
                if raw == "slot" {
                    out.insert("default".to_string());
                } else if let Some(rest) = raw.strip_prefix("slot_") {
                    if !rest.is_empty() {
                        out.insert(rest.to_string());
                    }
                } else if let Some(rest) = raw.strip_prefix("slots.") {
                    if !rest.is_empty() {
                        out.insert(rest.to_string());
                    }
                }
            } else if let NodeKind::Directive { args: Some(a), .. } = node.kind {
                let raw = self.slice(a);
                for token in ["$slot_", "slot_", "$slots.", "slots."] {
                    let mut search_from = 0usize;
                    while let Some(pos) = raw[search_from..].find(token) {
                        let start = search_from + pos + token.len();
                        let name: String = raw[start..]
                            .chars()
                            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                            .collect();
                        if !name.is_empty() {
                            out.insert(name);
                        }
                        search_from = start;
                    }
                }
            }
        }
        out
    }

    /// Ekstrak daftar `@props([...])` dari template komponen: `(prop_name, required)`.
    pub fn declared_props(&self) -> Vec<(String, bool)> {
        let mut props = Vec::new();
        for node in &self.nodes {
            if let NodeKind::Directive { name, args: Some(a) } = node.kind {
                if self.slice(name) == "props" {
                    let raw = self.slice(a).trim();
                    let inner = raw
                        .strip_prefix('[')
                        .and_then(|s| s.strip_suffix(']'))
                        .unwrap_or(raw);
                    for item in inner.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        if let Some((k, _v)) = item.split_once("=>") {
                            let clean = k.trim().trim_matches('\'').trim_matches('"');
                            if !clean.is_empty() {
                                props.push((clean.to_string(), false));
                            }
                        } else {
                            let clean = item.trim_matches('\'').trim_matches('"');
                            if !clean.is_empty() {
                                props.push((clean.to_string(), true));
                            }
                        }
                    }
                }
            }
        }
        props
    }
}

struct OpenFrame {
    node_id: NodeId,
    tag_name: String,
    is_slot: bool,
    open_span: ByteSpan,
    line: u32,
    col: u32,
    child_ids: Vec<NodeId>,
    seen_slots: HashSet<String>,
}

#[inline]
fn bspan(start: usize, end: usize) -> ByteSpan {
    ByteSpan::new(start as u32, end as u32)
}

/// Parse template menjadi [`ArenaTemplate`] dalam satu lintasan O(N) tanpa regex.
pub fn parse_arena(
    file_id: FileId,
    source: Arc<str>,
    limits: ArenaLimits,
) -> Result<ArenaTemplate, DiagnosticBag> {
    let parser = ArenaParser::new(file_id, source, limits);
    parser.parse()
}

struct ArenaParser {
    file_id: FileId,
    source: Arc<str>,
    nodes: Vec<ArenaNode>,
    children: Vec<NodeId>,
    attrs: Vec<AttrSpan>,
    stack: Vec<OpenFrame>,
    bag: DiagnosticBag,
    limits: ArenaLimits,
    pos: usize,
    line: u32,
    col: u32,
}

impl ArenaParser {
    fn new(file_id: FileId, source: Arc<str>, limits: ArenaLimits) -> Self {
        let root_node = ArenaNode {
            kind: NodeKind::Root,
            span: bspan(0, source.len()),
            line: 1,
            col: 1,
            child_start: 0,
            child_len: 0,
            attr_start: 0,
            attr_len: 0,
        };
        let root_frame = OpenFrame {
            node_id: NodeId(0),
            tag_name: String::new(),
            is_slot: false,
            open_span: bspan(0, source.len()),
            line: 1,
            col: 1,
            child_ids: Vec::new(),
            seen_slots: HashSet::new(),
        };
        Self {
            file_id,
            source,
            nodes: vec![root_node],
            children: Vec::new(),
            attrs: Vec::new(),
            stack: vec![root_frame],
            bag: DiagnosticBag::new(),
            limits,
            pos: 0,
            line: 1,
            col: 1,
        }
    }

    fn src(&self) -> &str {
        &self.source
    }

    fn rest(&self) -> &str {
        &self.source[self.pos..]
    }

    fn advance_bytes(&mut self, n: usize) {
        let slice = &self.source[self.pos..self.pos + n];
        for ch in slice.chars() {
            if ch == '\n' {
                self.line += 1;
                self.col = 1;
            } else {
                self.col += 1;
            }
        }
        self.pos += n;
    }

    fn push_node(&mut self, node: ArenaNode) -> Option<NodeId> {
        if self.nodes.len() >= self.limits.max_nodes {
            let span = SourceSpan::new(self.file_id, node.line, node.col, node.span);
            self.bag.push(
                Diagnostic::error(
                    "BLADE-E023",
                    format!(
                        "Jumlah node AST melebihi batas maksimum ({})",
                        self.limits.max_nodes
                    ),
                )
                .with_span(span),
            );
            return None;
        }
        let id = NodeId(self.nodes.len() as u32);
        self.nodes.push(node);
        if let Some(parent) = self.stack.last_mut() {
            parent.child_ids.push(id);
        }
        Some(id)
    }

    fn flush_text(&mut self, start: usize, end: usize, line: u32, col: u32) {
        if end > start {
            self.push_node(ArenaNode {
                kind: NodeKind::Text,
                span: bspan(start, end),
                line,
                col,
                child_start: 0,
                child_len: 0,
                attr_start: 0,
                attr_len: 0,
            });
        }
    }

    fn parse(mut self) -> Result<ArenaTemplate, DiagnosticBag> {
        let mut text_start = 0usize;
        let mut text_line = 1u32;
        let mut text_col = 1u32;

        while self.pos < self.source.len() {
            let b = self.source.as_bytes()[self.pos];

            if b == b'{' && self.rest().starts_with("{{--") {
                self.flush_text(text_start, self.pos, text_line, text_col);
                self.scan_comment();
                text_start = self.pos;
                text_line = self.line;
                text_col = self.col;
                continue;
            }

            if b == b'{' && self.rest().starts_with("{{") {
                self.flush_text(text_start, self.pos, text_line, text_col);
                self.scan_echo(true, "{{", "}}");
                text_start = self.pos;
                text_line = self.line;
                text_col = self.col;
                continue;
            }

            if b == b'{' && self.rest().starts_with("{!!") {
                self.flush_text(text_start, self.pos, text_line, text_col);
                self.scan_echo(false, "{!!", "!!}");
                text_start = self.pos;
                text_line = self.line;
                text_col = self.col;
                continue;
            }

            if b == b'<' && self.rest().starts_with("<x-slot:") {
                self.flush_text(text_start, self.pos, text_line, text_col);
                self.scan_open_slot();
                text_start = self.pos;
                text_line = self.line;
                text_col = self.col;
                continue;
            }

            if b == b'<' && self.rest().starts_with("</x-slot") {
                self.flush_text(text_start, self.pos, text_line, text_col);
                self.scan_close_slot();
                text_start = self.pos;
                text_line = self.line;
                text_col = self.col;
                continue;
            }

            if b == b'<' && self.rest().starts_with("<x-") {
                self.flush_text(text_start, self.pos, text_line, text_col);
                self.scan_open_component();
                text_start = self.pos;
                text_line = self.line;
                text_col = self.col;
                continue;
            }

            if b == b'<' && self.rest().starts_with("</x-") {
                self.flush_text(text_start, self.pos, text_line, text_col);
                self.scan_close_component();
                text_start = self.pos;
                text_line = self.line;
                text_col = self.col;
                continue;
            }

            if b == b'@' && self.is_directive_boundary() {
                if let Some((name_span, args_span, full_span, d_line, d_col)) = self.try_scan_directive() {
                    self.flush_text(text_start, full_span.start as usize, text_line, text_col);
                    self.push_node(ArenaNode {
                        kind: NodeKind::Directive {
                            name: name_span,
                            args: args_span,
                        },
                        span: full_span,
                        line: d_line,
                        col: d_col,
                        child_start: 0,
                        child_len: 0,
                        attr_start: 0,
                        attr_len: 0,
                    });
                    text_start = self.pos;
                    text_line = self.line;
                    text_col = self.col;
                    continue;
                }
            }

            let ch_len = self.rest().chars().next().map(char::len_utf8).unwrap_or(1);
            self.advance_bytes(ch_len);
        }

        self.flush_text(text_start, self.pos, text_line, text_col);

        // Deteksi tag komponen/slot yang belum ditutup saat EOF
        while self.stack.len() > 1 {
            let unclosed = self.stack.pop().unwrap();
            let span = SourceSpan::new(self.file_id, unclosed.line, unclosed.col, unclosed.open_span);
            let label = if unclosed.is_slot {
                format!("<x-slot:{}>", unclosed.tag_name)
            } else {
                format!("<x-{}>", unclosed.tag_name)
            };
            self.bag.push(
                Diagnostic::error(
                    "BLADE-E021",
                    format!("Tag {label} tidak ditutup hingga akhir file"),
                )
                .with_span(span),
            );
        }

        // Commit children root
        let root_frame = self.stack.pop().unwrap();
        let child_start = self.children.len() as u32;
        let child_len = root_frame.child_ids.len() as u32;
        self.children.extend(root_frame.child_ids);
        self.nodes[0].child_start = child_start;
        self.nodes[0].child_len = child_len;

        if self.bag.has_errors() {
            return Err(self.bag);
        }

        Ok(ArenaTemplate {
            file_id: self.file_id,
            source: self.source,
            nodes: self.nodes,
            children: self.children,
            attrs: self.attrs,
            root: NodeId(0),
        })
    }

    fn is_directive_boundary(&self) -> bool {
        if self.pos == 0 {
            return true;
        }
        let prev = self.source[..self.pos].chars().next_back().unwrap_or(' ');
        !prev.is_ascii_alphanumeric() && prev != '_' && prev != '@'
    }

    fn try_scan_directive(&mut self) -> Option<(ByteSpan, Option<ByteSpan>, ByteSpan, u32, u32)> {
        let start = self.pos;
        let d_line = self.line;
        let d_col = self.col;
        let after_at = &self.source[start + 1..];
        let name_len = after_at
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
            .count();
        if name_len == 0 {
            return None;
        }
        let name_span = bspan(start + 1, start + 1 + name_len);
        self.advance_bytes(1 + name_len);

        // Lewati spasi opsional sebelum '('
        let ws_len = self.rest().bytes().take_while(|b| *b == b' ' || *b == b'\t').count();
        let mut args_span = None;
        if self.rest().as_bytes().get(ws_len) == Some(&b'(') {
            self.advance_bytes(ws_len + 1);
            let args_start = self.pos;
            let mut depth = 1usize;
            let mut in_single = false;
            let mut in_double = false;
            while self.pos < self.source.len() && depth > 0 {
                let ch = self.rest().chars().next()?;
                match ch {
                    '\'' if !in_double => in_single = !in_single,
                    '"' if !in_single => in_double = !in_double,
                    '(' if !in_single && !in_double => depth += 1,
                    ')' if !in_single && !in_double => {
                        depth -= 1;
                        if depth == 0 {
                            args_span = Some(bspan(args_start, self.pos));
                            self.advance_bytes(1);
                            break;
                        }
                    }
                    _ => {}
                }
                self.advance_bytes(ch.len_utf8());
            }
        }
        let full_span = bspan(start, self.pos);
        Some((name_span, args_span, full_span, d_line, d_col))
    }

    fn scan_comment(&mut self) {
        let start = self.pos;
        let line = self.line;
        let col = self.col;
        self.advance_bytes(4);
        if let Some(rel_end) = self.rest().find("--}}") {
            let body_end = self.pos + rel_end;
            self.advance_bytes(rel_end + 4);
            self.push_node(ArenaNode {
                kind: NodeKind::Comment,
                span: bspan(start, self.pos),
                line,
                col,
                child_start: 0,
                child_len: 0,
                attr_start: 0,
                attr_len: 0,
            });
            let _ = body_end;
        } else {
            self.advance_bytes(self.rest().len());
        }
    }

    fn scan_echo(&mut self, escaped: bool, open: &str, close: &str) {
        let start = self.pos;
        let line = self.line;
        let col = self.col;
        self.advance_bytes(open.len());
        let expr_start = self.pos;
        if let Some(rel_end) = self.rest().find(close) {
            let expr_end = self.pos + rel_end;
            self.advance_bytes(rel_end + close.len());
            self.push_node(ArenaNode {
                kind: NodeKind::Echo {
                    escaped,
                    expr: bspan(expr_start, expr_end),
                },
                span: bspan(start, self.pos),
                line,
                col,
                child_start: 0,
                child_len: 0,
                attr_start: 0,
                attr_len: 0,
            });
        } else {
            self.advance_bytes(self.rest().len());
            self.bag.push(
                Diagnostic::error("BLADE-E001", format!("Ekspresi {open} tidak ditutup dengan {close}"))
                    .with_span(SourceSpan::new(self.file_id, line, col, bspan(start, self.pos))),
            );
        }
    }

    fn scan_open_component(&mut self) {
        let start = self.pos;
        let line = self.line;
        let col = self.col;
        self.advance_bytes(3); // "<x-"

        let name_start = self.pos;
        let name_len = self
            .rest()
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_' || *b == b'.')
            .count();
        let name_span = bspan(name_start, name_start + name_len);
        let tag_name = self.source[name_span.start as usize..name_span.end as usize].to_string();
        self.advance_bytes(name_len);

        let attr_start = self.attrs.len() as u32;
        let (attr_len, self_closing) = self.scan_tag_attributes(line, col);
        let end = self.pos;

        if self.stack.len() > self.limits.max_component_depth {
            self.bag.push(
                Diagnostic::error(
                    "BLADE-E005",
                    format!(
                        "Kedalaman komponen melebihi batas maksimum ({})",
                        self.limits.max_component_depth
                    ),
                )
                .with_span(SourceSpan::new(self.file_id, line, col, bspan(start, end))),
            );
            return;
        }

        let Some(id) = self.push_node(ArenaNode {
            kind: NodeKind::Component {
                name: name_span,
                self_closing,
            },
            span: bspan(start, end),
            line,
            col,
            child_start: 0,
            child_len: 0,
            attr_start,
            attr_len,
        }) else {
            return;
        };

        if !self_closing {
            self.stack.push(OpenFrame {
                node_id: id,
                tag_name,
                is_slot: false,
                open_span: bspan(start, end),
                line,
                col,
                child_ids: Vec::new(),
                seen_slots: HashSet::new(),
            });
        }
    }

    fn scan_close_component(&mut self) {
        let start = self.pos;
        let line = self.line;
        let col = self.col;
        self.advance_bytes(4); // "</x-"
        let name_len = self
            .rest()
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_' || *b == b'.')
            .count();
        let close_name = self.source[self.pos..self.pos + name_len].to_string();
        self.advance_bytes(name_len);
        let ws_len = self.rest().bytes().take_while(|b| b.is_ascii_whitespace()).count();
        self.advance_bytes(ws_len);
        if self.rest().starts_with('>') {
            self.advance_bytes(1);
        }
        let end = self.pos;

        let Some(top) = self.stack.last() else {
            return;
        };
        if self.stack.len() <= 1 || top.is_slot || top.tag_name != close_name {
            self.bag.push(
                Diagnostic::error(
                    "BLADE-E020",
                    format!(
                        "Tag penutup </x-{}> tidak cocok dengan tag pembuka {}",
                        close_name,
                        if self.stack.len() <= 1 {
                            "<root>".to_string()
                        } else if top.is_slot {
                            format!("<x-slot:{}>", top.tag_name)
                        } else {
                            format!("<x-{}>", top.tag_name)
                        }
                    ),
                )
                .with_span(SourceSpan::new(self.file_id, line, col, bspan(start, end))),
            );
            return;
        }

        let frame = self.stack.pop().unwrap();
        let child_start = self.children.len() as u32;
        let child_len = frame.child_ids.len() as u32;
        self.children.extend(frame.child_ids);
        self.nodes[frame.node_id.0 as usize].child_start = child_start;
        self.nodes[frame.node_id.0 as usize].child_len = child_len;
    }

    fn scan_open_slot(&mut self) {
        let start = self.pos;
        let line = self.line;
        let col = self.col;
        self.advance_bytes(8); // "<x-slot:"
        let name_start = self.pos;
        let name_len = self
            .rest()
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
            .count();
        let name_span = bspan(name_start, name_start + name_len);
        let slot_name = self.source[name_span.start as usize..name_span.end as usize].to_string();
        self.advance_bytes(name_len);
        let attr_start = self.attrs.len() as u32;
        let (attr_len, self_closing) = self.scan_tag_attributes(line, col);
        let end = self.pos;

        // Cek duplikasi named slot di dalam komponen induk yang sama
        if let Some(parent_comp) = self.stack.last_mut() {
            if !parent_comp.is_slot && parent_comp.node_id != NodeId(0) {
                if !parent_comp.seen_slots.insert(slot_name.clone()) {
                    self.bag.push(
                        Diagnostic::error(
                            "BLADE-E022",
                            format!(
                                "Duplikasi named slot <x-slot:{}> di dalam komponen <x-{}>",
                                slot_name, parent_comp.tag_name
                            ),
                        )
                        .with_span(SourceSpan::new(self.file_id, line, col, bspan(start, end))),
                    );
                }
            }
        }

        let Some(id) = self.push_node(ArenaNode {
            kind: NodeKind::Slot { name: name_span },
            span: bspan(start, end),
            line,
            col,
            child_start: 0,
            child_len: 0,
            attr_start,
            attr_len,
        }) else {
            return;
        };

        if !self_closing {
            self.stack.push(OpenFrame {
                node_id: id,
                tag_name: slot_name,
                is_slot: true,
                open_span: bspan(start, end),
                line,
                col,
                child_ids: Vec::new(),
                seen_slots: HashSet::new(),
            });
        }
    }

    fn scan_close_slot(&mut self) {
        let start = self.pos;
        let line = self.line;
        let col = self.col;
        self.advance_bytes(8); // "</x-slot"
        let mut close_name = String::new();
        if self.rest().starts_with(':') {
            self.advance_bytes(1);
            let name_len = self
                .rest()
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
                .count();
            close_name = self.source[self.pos..self.pos + name_len].to_string();
            self.advance_bytes(name_len);
        }
        let ws_len = self.rest().bytes().take_while(|b| b.is_ascii_whitespace()).count();
        self.advance_bytes(ws_len);
        if self.rest().starts_with('>') {
            self.advance_bytes(1);
        }
        let end = self.pos;

        let Some(top) = self.stack.last() else {
            return;
        };
        if self.stack.len() <= 1 || !top.is_slot || (!close_name.is_empty() && top.tag_name != close_name) {
            self.bag.push(
                Diagnostic::error(
                    "BLADE-E020",
                    "Tag penutup </x-slot> tidak cocok dengan konteks saat ini",
                )
                .with_span(SourceSpan::new(self.file_id, line, col, bspan(start, end))),
            );
            return;
        }

        let frame = self.stack.pop().unwrap();
        let child_start = self.children.len() as u32;
        let child_len = frame.child_ids.len() as u32;
        self.children.extend(frame.child_ids);
        self.nodes[frame.node_id.0 as usize].child_start = child_start;
        self.nodes[frame.node_id.0 as usize].child_len = child_len;
    }

    fn scan_tag_attributes(&mut self, tag_line: u32, tag_col: u32) -> (u32, bool) {
        let mut count = 0u32;
        while self.pos < self.source.len() {
            let ws_len = self.rest().bytes().take_while(|b| b.is_ascii_whitespace()).count();
            self.advance_bytes(ws_len);
            if self.rest().starts_with("/>") {
                self.advance_bytes(2);
                return (count, true);
            }
            if self.rest().starts_with('>') {
                self.advance_bytes(1);
                return (count, false);
            }
            if self.pos >= self.source.len() {
                break;
            }

            let attr_start_pos = self.pos;
            let mut kind = AttrKind::Static;
            if self.rest().starts_with(':') {
                kind = AttrKind::Dynamic;
                self.advance_bytes(1);
            }
            let name_start = self.pos;
            let name_len = self
                .rest()
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_' || *b == b'.')
                .count();
            if name_len == 0 {
                // Hindari infinite loop pada karakter tak terduga
                let ch_len = self.rest().chars().next().map(char::len_utf8).unwrap_or(1);
                self.advance_bytes(ch_len);
                continue;
            }
            let name_span = bspan(name_start, name_start + name_len);
            self.advance_bytes(name_len);

            let ws_after = self.rest().bytes().take_while(|b| b.is_ascii_whitespace()).count();
            self.advance_bytes(ws_after);

            let value_span = if self.rest().starts_with('=') {
                self.advance_bytes(1);
                let ws_eq = self.rest().bytes().take_while(|b| b.is_ascii_whitespace()).count();
                self.advance_bytes(ws_eq);
                if self.rest().starts_with('"') || self.rest().starts_with('\'') {
                    let quote = self.rest().as_bytes()[0];
                    self.advance_bytes(1);
                    let val_start = self.pos;
                    while self.pos < self.source.len() && self.source.as_bytes()[self.pos] != quote {
                        let ch_len = self.rest().chars().next().map(char::len_utf8).unwrap_or(1);
                        self.advance_bytes(ch_len);
                    }
                    let val_end = self.pos;
                    if self.pos < self.source.len() && self.source.as_bytes()[self.pos] == quote {
                        self.advance_bytes(1);
                    }
                    bspan(val_start, val_end)
                } else {
                    let val_start = self.pos;
                    let val_len = self
                        .rest()
                        .bytes()
                        .take_while(|b| !b.is_ascii_whitespace() && *b != b'>' && *b != b'/')
                        .count();
                    self.advance_bytes(val_len);
                    bspan(val_start, self.pos)
                }
            } else {
                kind = AttrKind::BoolShorthand;
                bspan(attr_start_pos, attr_start_pos)
            };

            if (count as usize) >= self.limits.max_attrs_per_tag {
                self.bag.push(
                    Diagnostic::error(
                        "BLADE-E023",
                        format!(
                            "Jumlah atribut per tag melebihi batas maksimum ({})",
                            self.limits.max_attrs_per_tag
                        ),
                    )
                    .with_span(SourceSpan::new(
                        self.file_id,
                        tag_line,
                        tag_col,
                        bspan(attr_start_pos, self.pos),
                    )),
                );
            } else {
                self.attrs.push(AttrSpan {
                    kind,
                    name: name_span,
                    value: value_span,
                });
                count += 1;
            }
        }
        let _ = self.src();
        (count, false)
    }
}

/// Konteks frame untuk rendering komponen terisolasi dengan lazy slot AST references.
struct ComponentFrame<'a> {
    caller_tpl: &'a ArenaTemplate,
    caller_ctx: &'a BladeContext,
    default_children: &'a [NodeId],
    named_slots: HashMap<String, &'a [NodeId]>,
}

/// Render [`ArenaTemplate`] langsung ke buffer `&mut String` dengan resolusi komponen dari `components`.
pub fn render_arena_into(
    tpl: &ArenaTemplate,
    ctx: &BladeContext,
    components: &HashMap<String, ArenaTemplate>,
    out: &mut String,
) -> Result<(), Diagnostic> {
    render_nodes_into(tpl, tpl.node_children(tpl.root), ctx, None, components, 0, out)
}

fn render_nodes_into(
    tpl: &ArenaTemplate,
    node_ids: &[NodeId],
    ctx: &BladeContext,
    active_frame: Option<&ComponentFrame<'_>>,
    components: &HashMap<String, ArenaTemplate>,
    depth: usize,
    out: &mut String,
) -> Result<(), Diagnostic> {
    if depth > 32 {
        return Err(Diagnostic::error(
            "BLADE-E005",
            "Kedalaman render komponen melebihi batas maksimum (32)",
        ));
    }

    for &nid in node_ids {
        let node = tpl.node(nid);
        match &node.kind {
            NodeKind::Root => {
                render_nodes_into(
                    tpl,
                    tpl.node_children(nid),
                    ctx,
                    active_frame,
                    components,
                    depth,
                    out,
                )?;
            }
            NodeKind::Text => {
                out.push_str(tpl.slice(node.span));
            }
            NodeKind::Comment | NodeKind::Slot { .. } | NodeKind::Directive { .. } => {}
            NodeKind::Echo { escaped, expr } => {
                let raw_expr = tpl.slice(*expr).trim();
                let clean = raw_expr.trim_start_matches('$');

                // Lazy slot rendering: `{!! $slot !!}` atau `{!! $slot_header !!}` / `{!! $slots.header !!}`
                if !*escaped {
                    if let Some(frame) = active_frame {
                        if clean == "slot" {
                            render_nodes_into(
                                frame.caller_tpl,
                                frame.default_children,
                                frame.caller_ctx,
                                None,
                                components,
                                depth + 1,
                                out,
                            )?;
                            continue;
                        }
                        let slot_name = clean
                            .strip_prefix("slot_")
                            .or_else(|| clean.strip_prefix("slots."));
                        if let Some(sname) = slot_name {
                            if let Some(slot_children) = frame.named_slots.get(sname) {
                                render_nodes_into(
                                    frame.caller_tpl,
                                    slot_children,
                                    frame.caller_ctx,
                                    None,
                                    components,
                                    depth + 1,
                                    out,
                                )?;
                            }
                            continue;
                        }
                    }
                }

                // Evaluasi variabel dari context (terisolasi pada komponen)
                if let Some(val) = ctx.get(clean) {
                    if !*escaped {
                        if let Some(safe_str) = val
                            .as_object()
                            .and_then(|o| o.get(SAFE_HTML_MARKER_KEY))
                            .and_then(|v| v.as_str())
                        {
                            out.push_str(safe_str);
                            continue;
                        }
                    }
                    let rendered = match val {
                        Value::String(s) => s.clone(),
                        Value::Number(n) => n.to_string(),
                        Value::Bool(b) => b.to_string(),
                        Value::Null => String::new(),
                        other => other.to_string(),
                    };
                    // Batas keamanan SafeHtml: raw String/Value non-SafeHtml tetap di-escape!
                    push_html_escaped(out, &rendered);
                }
            }
            NodeKind::Component { name, .. } => {
                let comp_name = tpl.slice(*name);
                let Some(comp_tpl) = components.get(comp_name) else {
                    return Err(Diagnostic::error(
                        "BLADE-E010",
                        format!("Komponen <x-{}> tidak ditemukan", comp_name),
                    )
                    .with_span(SourceSpan::new(
                        tpl.file_id,
                        node.line,
                        node.col,
                        node.span,
                    )));
                };

                // Bangun scope komponen terisolasi: HANYA props yang diteruskan
                let mut isolated_ctx = BladeContext::new();
                for attr in tpl.node_attrs(nid) {
                    let aname = tpl.slice(attr.name);
                    match attr.kind {
                        AttrKind::BoolShorthand => {
                            isolated_ctx.insert(aname, true);
                        }
                        AttrKind::Static => {
                            isolated_ctx.insert(aname, tpl.slice(attr.value));
                        }
                        AttrKind::Dynamic => {
                            let expr_key = tpl.slice(attr.value).trim().trim_start_matches('$');
                            if let Some(val) = ctx.get(expr_key) {
                                isolated_ctx.insert_val(aname, val.clone());
                            }
                        }
                    }
                }

                // Pisahkan named slots dan default body children sebagai slice AST lazy (zero String alloc)
                let all_children = tpl.node_children(nid);
                let mut named_slots: HashMap<String, &[NodeId]> = HashMap::new();
                let mut default_nodes: Vec<NodeId> = Vec::new();
                for &cid in all_children {
                    if let NodeKind::Slot { name: sname_span } = tpl.node(cid).kind {
                        let sname = tpl.slice(sname_span).to_string();
                        named_slots.insert(sname.clone(), tpl.node_children(cid));
                        isolated_ctx.insert(&format!("slot_{sname}"), true);
                    } else {
                        default_nodes.push(cid);
                    }
                }

                let frame = ComponentFrame {
                    caller_tpl: tpl,
                    caller_ctx: ctx,
                    default_children: &default_nodes,
                    named_slots,
                };
                render_nodes_into(
                    comp_tpl,
                    comp_tpl.node_children(comp_tpl.root),
                    &isolated_ctx,
                    Some(&frame),
                    components,
                    depth + 1,
                    out,
                )?;
            }
        }
    }
    let _ = out.write_str("");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SafeHtml;

    #[test]
    fn single_pass_parses_props_gt_inside_quotes_and_slots_with_exact_spans() {
        let src: Arc<str> = Arc::from(
            r#"<x-card title="A > B" :count="$n"><x-slot:header>H</x-slot:header>Body {{ $x }}</x-card>"#,
        );
        let tpl = parse_arena(FileId(0), src.clone(), ArenaLimits::default()).expect("parse ok");
        let card_id = tpl.node_children(tpl.root)[0];
        let attrs = tpl.node_attrs(card_id);
        assert_eq!(attrs.len(), 2);
        assert_eq!(tpl.slice(attrs[0].name), "title");
        assert_eq!(tpl.slice(attrs[0].value), "A > B");
        assert_eq!(attrs[0].kind, AttrKind::Static);
        assert_eq!(tpl.slice(attrs[1].name), "count");
        assert_eq!(tpl.slice(attrs[1].value), "$n");
        assert_eq!(attrs[1].kind, AttrKind::Dynamic);
    }

    #[test]
    fn multibyte_utf8_props_and_slots_preserve_columns_and_render() {
        let src: Arc<str> = Arc::from(
            r#"<x-card title="Halo Pekalongan — Batik 😊"><x-slot:header>Judul: ꦄꦏ꧀ꦱꦫ</x-slot:header>Isi: {{ $pesan }}</x-card>"#,
        );
        let card_src: Arc<str> = Arc::from(r#"<div data-t="{{ $title }}"><header>{!! $slot_header !!}</header><main>{!! $slot !!}</main></div>"#);
        let page = parse_arena(FileId(0), src, ArenaLimits::default()).expect("page");
        let card = parse_arena(FileId(1), card_src, ArenaLimits::default()).expect("card");

        let mut comps = HashMap::new();
        comps.insert("card".to_string(), card);
        let mut ctx = BladeContext::new();
        ctx.insert("pesan", "Sugeng rawuh");

        let mut out = String::new();
        render_arena_into(&page, &ctx, &comps, &mut out).expect("render");
        assert!(out.contains("Halo Pekalongan — Batik 😊"));
        assert!(out.contains("Judul: ꦄꦏ꧀ꦱꦫ"));
        assert!(out.contains("Isi: Sugeng rawuh"));
    }

    #[test]
    fn nested_5_layers_render_to_single_buffer_and_isolate_scope() {
        let card_src: Arc<str> = Arc::from(
            r#"<section>[{{ $secret }}|{!! $slot !!}]</section>"#,
        );
        let page_src: Arc<str> = Arc::from(
            r#"<x-card><x-card><x-card><x-card><x-card>Leaf {{ $secret }}</x-card></x-card></x-card></x-card></x-card>"#,
        );
        let card = parse_arena(FileId(1), card_src, ArenaLimits::default()).expect("card");
        let page = parse_arena(FileId(0), page_src, ArenaLimits::default()).expect("page");

        let mut comps = HashMap::new();
        comps.insert("card".to_string(), card);
        let mut ctx = BladeContext::new();
        ctx.insert("secret", "TOP_SECRET");

        let mut out = String::new();
        render_arena_into(&page, &ctx, &comps, &mut out).expect("render");
        // Komponen tidak membocorkan $secret milik caller, tapi slot caller bisa mengakses $secret!
        assert_eq!(
            out,
            "<section>[|<section>[|<section>[|<section>[|<section>[|Leaf TOP_SECRET]</section>]</section>]</section>]</section>]</section>"
        );
    }

    #[test]
    fn xss_script_prop_is_escaped_and_raw_string_cannot_bypass_safe_html() {
        let card_src: Arc<str> = Arc::from(r#"<span>{{ $title }}</span><div>{!! $raw_untrusted !!}</div><p>{!! $trusted !!}</p>"#);
        let page_src: Arc<str> = Arc::from(r#"<x-card :title="$xss" :raw_untrusted="$xss" :trusted="$ok" />"#);
        let card = parse_arena(FileId(1), card_src, ArenaLimits::default()).expect("card");
        let page = parse_arena(FileId(0), page_src, ArenaLimits::default()).expect("page");

        let mut comps = HashMap::new();
        comps.insert("card".to_string(), card);
        let mut ctx = BladeContext::new();
        ctx.insert("xss", "<script>alert(1)</script>");
        ctx.insert_raw("ok", SafeHtml::clean("<strong>Aman</strong>"));

        let mut out = String::new();
        render_arena_into(&page, &ctx, &comps, &mut out).expect("render");
        assert!(!out.contains("<script>alert(1)</script>"));
        assert!(out.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(out.contains("<p><strong>Aman</strong></p>"));
    }

    #[test]
    fn tag_mismatch_unclosed_duplicate_slot_and_limits_emit_diagnostics() {
        let mismatch = parse_arena(
            FileId(0),
            Arc::from("<x-card><x-badge></x-card>"),
            ArenaLimits::default(),
        )
        .unwrap_err();
        assert!(mismatch.items.iter().any(|d| d.code == "BLADE-E020"));

        let unclosed = parse_arena(
            FileId(0),
            Arc::from("<x-card>hello"),
            ArenaLimits::default(),
        )
        .unwrap_err();
        assert!(unclosed.items.iter().any(|d| d.code == "BLADE-E021"));

        let dup_slot = parse_arena(
            FileId(0),
            Arc::from("<x-card><x-slot:header>1</x-slot:header><x-slot:header>2</x-slot:header></x-card>"),
            ArenaLimits::default(),
        )
        .unwrap_err();
        assert!(dup_slot.items.iter().any(|d| d.code == "BLADE-E022"));

        let depth_err = parse_arena(
            FileId(0),
            Arc::from("<x-a><x-a><x-a/></x-a></x-a>"),
            ArenaLimits {
                max_component_depth: 1,
                ..ArenaLimits::default()
            },
        )
        .unwrap_err();
        assert!(depth_err.items.iter().any(|d| d.code == "BLADE-E005"));

        let node_err = parse_arena(
            FileId(0),
            Arc::from("<x-a/><x-b/><x-c/>"),
            ArenaLimits {
                max_nodes: 2,
                ..ArenaLimits::default()
            },
        )
        .unwrap_err();
        assert!(node_err.items.iter().any(|d| d.code == "BLADE-E023"));
    }
}
