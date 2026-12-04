//! Pakem Blade Compiler V2 — Abstract Syntax Tree (Phase 3)
//!
//! Merepresentasikan struktur sintaks template Blade setelah tahap parsing.
//! Setiap node menyimpan [`Span`] untuk diagnostik dan borrow slice `&'a str`
//! langsung dari source template (zero-copy).

use crate::lexer::Span;

/// Root AST dari satu template Blade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateAst<'a> {
    pub nodes: Vec<Node<'a>>,
}

/// Node utama pada AST Pakem Blade V2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node<'a> {
    /// Teks HTML/statis biasa.
    Text { text: &'a str, span: Span },

    /// Komentar Blade (`{{-- ... --}}`).
    Comment { text: &'a str, span: Span },

    /// Output interpolasi (`{{ expr }}` jika `escaped = true`, `{!! expr !!}` jika `false`).
    Echo {
        expr: &'a str,
        escaped: bool,
        span: Span,
    },

    /// Blok kondisional (`@if`, `@unless`, `@isset`, `@empty`, `@auth`, `@guest`, `@can`, `@cannot`, `@role`, `@production`, `@env`).
    If {
        branches: Vec<ConditionalBranch<'a>>,
        else_body: Option<Vec<Node<'a>>>,
        span: Span,
    },

    /// Blok perulangan `@foreach(...) ... @endforeach` atau `@forelse(...) ... @empty ... @endforelse`.
    ForEach {
        expr: &'a str,
        body: Vec<Node<'a>>,
        empty_body: Option<Vec<Node<'a>>>,
        is_forelse: bool,
        span: Span,
    },

    /// Blok perulangan `@for(...) ... @endfor`.
    For {
        expr: &'a str,
        body: Vec<Node<'a>>,
        span: Span,
    },

    /// Blok percabangan `@switch(expr) ... @case(...) ... @default ... @endswitch`.
    Switch {
        expr: &'a str,
        cases: Vec<SwitchCase<'a>>,
        default_body: Option<Vec<Node<'a>>>,
        span: Span,
    },

    /// `@section('name', 'val')` (inline) atau `@section('name') ... @endsection/@stop/@show`.
    Section {
        name: &'a str,
        inline_value: Option<&'a str>,
        body: Vec<Node<'a>>,
        span: Span,
    },

    /// `@push('name') ... @endpush` atau `@prepend('name') ... @endprepend`.
    StackOp {
        kind: StackOpKind,
        name: &'a str,
        body: Vec<Node<'a>>,
        span: Span,
    },

    /// `@once ... @endonce`.
    Once { body: Vec<Node<'a>>, span: Span },

    /// `@error('field') ... @enderror`.
    ErrorBlock {
        field: &'a str,
        body: Vec<Node<'a>>,
        span: Span,
    },

    /// `@fragment('name') ... @endfragment`.
    Fragment {
        name: &'a str,
        body: Vec<Node<'a>>,
        span: Span,
    },

    /// Direktif inline tanpa blok penutup (`@extends`, `@yield`, `@include*`, `@csrf`, `@wasm`, `@eval_is`, `@is`, custom directives, dll.).
    InlineDirective {
        name: &'a str,
        args: Option<&'a str>,
        span: Span,
    },

    /// Tag komponen Blade (`<x-name ... />` atau `<x-name ...> ... </x-name>`).
    Component {
        name: &'a str,
        raw_attrs: &'a str,
        slots: Vec<ComponentSlot<'a>>,
        body: Vec<Node<'a>>,
        self_closing: bool,
        span: Span,
    },
}

/// Varian direktif kondisional yang didukung.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConditionalKind {
    If,
    ElseIf,
    Unless,
    Isset,
    Empty,
    HasSection,
    Auth,
    Guest,
    Can,
    Cannot,
    Role,
    Production,
    Env,
}

/// Satu cabang kondisi pada blok [`Node::If`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConditionalBranch<'a> {
    pub kind: ConditionalKind,
    pub condition: Option<&'a str>,
    pub body: Vec<Node<'a>>,
    pub span: Span,
}

/// Satu cabang `@case(...)` pada blok [`Node::Switch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchCase<'a> {
    pub value: &'a str,
    pub body: Vec<Node<'a>>,
    pub span: Span,
}

/// Jenis operasi stack (`@push` atau `@prepend`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StackOpKind {
    Push,
    Prepend,
}

/// Named slot di dalam komponen (`<x-slot:header>` atau `<x-slot name="header">`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentSlot<'a> {
    pub name: &'a str,
    pub body: Vec<Node<'a>>,
    pub span: Span,
}
