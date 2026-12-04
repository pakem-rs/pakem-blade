//! Pakem Blade Compiler V2 — Parser (Phase 3)
//!
//! Mengubah deretan [`Token`] dari [`crate::lexer`] menjadi [`TemplateAst`] terstruktur,
//! memvalidasi nesting blok direktif, dan melaporkan error beserta [`Span`].
//! Modul ini independen dari renderer existing.

use crate::ast::{
    ComponentSlot, ConditionalBranch, ConditionalKind, Node, StackOpKind, SwitchCase, TemplateAst,
};
use crate::lexer::{BladeError, BladeErrorKind, Span, Token, TokenKind, tokenize};

/// Tokenisasi dan parse `source` menjadi [`TemplateAst`].
pub fn parse(source: &str) -> Result<TemplateAst<'_>, BladeError> {
    let tokens = tokenize(source)?;
    parse_tokens(&tokens)
}

/// Parse slice [`Token`] menjadi [`TemplateAst`].
pub fn parse_tokens<'a>(tokens: &[Token<'a>]) -> Result<TemplateAst<'a>, BladeError> {
    let mut parser = Parser { tokens, cursor: 0 };
    let nodes = parser.parse_until(&StopCondition::Eof)?;
    Ok(TemplateAst { nodes })
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum StopCondition<'a> {
    Eof,
    Conditional { expected_end: &'static str },
    ForEach,
    ForElse { in_empty: bool },
    For,
    Switch,
    Section,
    Push,
    Prepend,
    Once,
    ErrorBlock,
    Fragment,
    Component { name: &'a str },
    Slot,
}

struct Parser<'a, 't> {
    tokens: &'t [Token<'a>],
    cursor: usize,
}

impl<'a, 't> Parser<'a, 't> {
    fn peek(&self) -> Option<&'t Token<'a>> {
        self.tokens.get(self.cursor)
    }

    fn advance(&mut self) -> Option<&'t Token<'a>> {
        let tok = self.tokens.get(self.cursor);
        if tok.is_some() {
            self.cursor += 1;
        }
        tok
    }

    fn parse_until(&mut self, stop: &StopCondition<'a>) -> Result<Vec<Node<'a>>, BladeError> {
        let mut nodes = Vec::new();

        while let Some(tok) = self.peek() {
            match &tok.kind {
                TokenKind::Eof => {
                    if *stop == StopCondition::Eof {
                        self.advance();
                        return Ok(nodes);
                    }
                    return Err(Self::unclosed_error(stop, tok.span));
                }
                TokenKind::Text(text) => {
                    let span = tok.span;
                    self.advance();
                    nodes.push(Node::Text { text, span });
                }
                TokenKind::Comment(text) => {
                    let span = tok.span;
                    self.advance();
                    nodes.push(Node::Comment { text, span });
                }
                TokenKind::EchoEscaped { raw_expr } => {
                    let span = tok.span;
                    self.advance();
                    nodes.push(Node::Echo {
                        expr: raw_expr,
                        escaped: true,
                        span,
                    });
                }
                TokenKind::EchoRaw { raw_expr } => {
                    let span = tok.span;
                    self.advance();
                    nodes.push(Node::Echo {
                        expr: raw_expr,
                        escaped: false,
                        span,
                    });
                }
                TokenKind::ComponentClose { name } => match stop {
                    StopCondition::Component { name: open_name } if name == open_name => {
                        return Ok(nodes);
                    }
                    StopCondition::Slot if *name == "slot" || name.starts_with("slot:") => {
                        return Ok(nodes);
                    }
                    StopCondition::Component { name: open_name } => {
                        return Err(BladeError::new(
                            BladeErrorKind::MismatchedClosingDirective,
                            tok.span,
                            format!(
                                "Mengharapkan penutup `</x-{}>`, tetapi menemukan `</x-{}>`.",
                                open_name, name
                            ),
                        ));
                    }
                    StopCondition::Slot => {
                        return Err(BladeError::new(
                            BladeErrorKind::MismatchedClosingDirective,
                            tok.span,
                            format!(
                                "Mengharapkan penutup `</x-slot>`, tetapi menemukan `</x-{}>`.",
                                name
                            ),
                        ));
                    }
                    _ => {
                        return Err(BladeError::new(
                            BladeErrorKind::UnexpectedClosingDirective,
                            tok.span,
                            format!(
                                "Tag penutup komponen `</x-{}>` tidak memiliki pembuka yang sesuai.",
                                name
                            ),
                        ));
                    }
                },
                TokenKind::ComponentOpen {
                    name,
                    raw_attrs,
                    self_closing,
                } => {
                    let span = tok.span;
                    let name = *name;
                    let raw_attrs = *raw_attrs;
                    let self_closing = *self_closing;
                    self.advance();
                    nodes.push(self.parse_component(name, raw_attrs, self_closing, span)?);
                }
                TokenKind::Directive { name, args } => {
                    let name = *name;
                    let args = *args;
                    let span = tok.span;

                    if Self::is_terminator_for(stop, name) {
                        return Ok(nodes);
                    }

                    if Self::is_block_terminator_name(name) {
                        return Err(Self::unexpected_or_mismatched_terminator(stop, name, span));
                    }

                    self.advance();
                    nodes.push(self.parse_directive(name, args, span)?);
                }
            }
        }

        if *stop == StopCondition::Eof {
            Ok(nodes)
        } else {
            let eof_span = self
                .tokens
                .last()
                .map(|t| t.span)
                .unwrap_or_else(|| Span::new(0, 0, 1, 1));
            Err(Self::unclosed_error(stop, eof_span))
        }
    }

    fn is_terminator_for(stop: &StopCondition<'_>, name: &str) -> bool {
        match stop {
            StopCondition::Conditional { expected_end } => {
                matches!(name, "elseif" | "else" | "endif") || name == *expected_end
            }
            StopCondition::ForEach => name == "endforeach",
            StopCondition::ForElse { in_empty } => {
                if *in_empty {
                    name == "endforelse"
                } else {
                    matches!(name, "empty" | "endforelse")
                }
            }
            StopCondition::For => name == "endfor",
            StopCondition::Switch => matches!(name, "case" | "default" | "break" | "endswitch"),
            StopCondition::Section => matches!(name, "endsection" | "stop" | "show"),
            StopCondition::Push => name == "endpush",
            StopCondition::Prepend => name == "endprepend",
            StopCondition::Once => name == "endonce",
            StopCondition::ErrorBlock => name == "enderror",
            StopCondition::Fragment => name == "endfragment",
            StopCondition::Eof | StopCondition::Component { .. } | StopCondition::Slot => false,
        }
    }

    fn is_block_terminator_name(name: &str) -> bool {
        matches!(
            name,
            "elseif"
                | "else"
                | "endif"
                | "endunless"
                | "endisset"
                | "endempty"
                | "endauth"
                | "endguest"
                | "endcan"
                | "endcannot"
                | "endrole"
                | "endproduction"
                | "endenv"
                | "endforeach"
                | "endforelse"
                | "endfor"
                | "case"
                | "default"
                | "break"
                | "endswitch"
                | "endsection"
                | "stop"
                | "show"
                | "endpush"
                | "endprepend"
                | "endonce"
                | "enderror"
                | "endfragment"
        )
    }

    fn unexpected_or_mismatched_terminator(
        stop: &StopCondition<'_>,
        found: &str,
        span: Span,
    ) -> BladeError {
        if let Some(expected) = Self::expected_closing_label(stop) {
            BladeError::new(
                BladeErrorKind::MismatchedClosingDirective,
                span,
                format!(
                    "Mengharapkan penutup `{}`, tetapi menemukan `@{}`.",
                    expected, found
                ),
            )
        } else {
            BladeError::new(
                BladeErrorKind::UnexpectedClosingDirective,
                span,
                format!(
                    "Direktif `@{}` tidak memiliki blok pembuka yang sesuai.",
                    found
                ),
            )
        }
    }

    fn unclosed_error(stop: &StopCondition<'_>, span: Span) -> BladeError {
        let expected = Self::expected_closing_label(stop).unwrap_or("penutup blok");
        BladeError::new(
            BladeErrorKind::UnclosedDirectiveBlock,
            span,
            format!("Blok direktif tidak ditutup; mengharapkan `{}`.", expected),
        )
        .with_hint(format!("Tambahkan `{}` sebelum akhir template.", expected))
    }

    fn expected_closing_label(stop: &StopCondition<'_>) -> Option<&'static str> {
        match stop {
            StopCondition::Eof => None,
            StopCondition::Conditional { expected_end } => Some(expected_end),
            StopCondition::ForEach => Some("@endforeach"),
            StopCondition::ForElse { .. } => Some("@endforelse"),
            StopCondition::For => Some("@endfor"),
            StopCondition::Switch => Some("@endswitch"),
            StopCondition::Section => Some("@endsection"),
            StopCondition::Push => Some("@endpush"),
            StopCondition::Prepend => Some("@endprepend"),
            StopCondition::Once => Some("@endonce"),
            StopCondition::ErrorBlock => Some("@enderror"),
            StopCondition::Fragment => Some("@endfragment"),
            StopCondition::Component { .. } => Some("</x-...>"),
            StopCondition::Slot => Some("</x-slot>"),
        }
    }

    fn require_non_empty_args(
        name: &str,
        args: Option<&'a str>,
        span: Span,
    ) -> Result<&'a str, BladeError> {
        match args.map(str::trim).filter(|s| !s.is_empty()) {
            Some(a) => Ok(a),
            None => Err(BladeError::new(
                BladeErrorKind::EmptyDirectiveCondition,
                span,
                format!("Direktif `@{}` membutuhkan argumen/kondisi.", name),
            )),
        }
    }

    fn strip_outer_quotes(raw: &'a str) -> &'a str {
        let t = raw.trim();
        if t.len() >= 2
            && ((t.starts_with('\'') && t.ends_with('\''))
                || (t.starts_with('"') && t.ends_with('"')))
        {
            &t[1..t.len() - 1]
        } else {
            t
        }
    }

    fn parse_directive(
        &mut self,
        name: &'a str,
        args: Option<&'a str>,
        span: Span,
    ) -> Result<Node<'a>, BladeError> {
        match name {
            "if" => self.parse_conditional(ConditionalKind::If, "@endif", name, args, true, span),
            "unless" => self.parse_conditional(
                ConditionalKind::Unless,
                "@endunless",
                name,
                args,
                true,
                span,
            ),
            "isset" => {
                self.parse_conditional(ConditionalKind::Isset, "@endisset", name, args, true, span)
            }
            "empty" => {
                self.parse_conditional(ConditionalKind::Empty, "@endempty", name, args, true, span)
            }
            "hasSection" => self.parse_conditional(
                ConditionalKind::HasSection,
                "@endif",
                name,
                args,
                true,
                span,
            ),
            "auth" => {
                self.parse_conditional(ConditionalKind::Auth, "@endauth", name, args, false, span)
            }
            "guest" => {
                self.parse_conditional(ConditionalKind::Guest, "@endguest", name, args, false, span)
            }
            "can" => {
                self.parse_conditional(ConditionalKind::Can, "@endcan", name, args, true, span)
            }
            "cannot" => self.parse_conditional(
                ConditionalKind::Cannot,
                "@endcannot",
                name,
                args,
                true,
                span,
            ),
            "role" => {
                self.parse_conditional(ConditionalKind::Role, "@endrole", name, args, true, span)
            }
            "production" => self.parse_conditional(
                ConditionalKind::Production,
                "@endproduction",
                name,
                args,
                false,
                span,
            ),
            "env" => {
                self.parse_conditional(ConditionalKind::Env, "@endenv", name, args, true, span)
            }
            "foreach" => {
                let expr = Self::require_non_empty_args(name, args, span)?;
                let body = self.parse_until(&StopCondition::ForEach)?;
                let close = self.advance();
                let end_span = close.map(|t| t.span).unwrap_or(span);
                Ok(Node::ForEach {
                    expr,
                    body,
                    empty_body: None,
                    is_forelse: false,
                    span: Span::new(span.start, end_span.end, span.line, span.col),
                })
            }
            "forelse" => self.parse_forelse(args, span),
            "for" => {
                let expr = Self::require_non_empty_args(name, args, span)?;
                let body = self.parse_until(&StopCondition::For)?;
                let close = self.advance();
                let end_span = close.map(|t| t.span).unwrap_or(span);
                Ok(Node::For {
                    expr,
                    body,
                    span: Span::new(span.start, end_span.end, span.line, span.col),
                })
            }
            "switch" => self.parse_switch(args, span),
            "section" => self.parse_section(args, span),
            "push" => {
                let raw_name = Self::require_non_empty_args(name, args, span)?;
                let body = self.parse_until(&StopCondition::Push)?;
                let close = self.advance();
                let end_span = close.map(|t| t.span).unwrap_or(span);
                Ok(Node::StackOp {
                    kind: StackOpKind::Push,
                    name: Self::strip_outer_quotes(raw_name),
                    body,
                    span: Span::new(span.start, end_span.end, span.line, span.col),
                })
            }
            "prepend" => {
                let raw_name = Self::require_non_empty_args(name, args, span)?;
                let body = self.parse_until(&StopCondition::Prepend)?;
                let close = self.advance();
                let end_span = close.map(|t| t.span).unwrap_or(span);
                Ok(Node::StackOp {
                    kind: StackOpKind::Prepend,
                    name: Self::strip_outer_quotes(raw_name),
                    body,
                    span: Span::new(span.start, end_span.end, span.line, span.col),
                })
            }
            "once" => {
                let body = self.parse_until(&StopCondition::Once)?;
                let close = self.advance();
                let end_span = close.map(|t| t.span).unwrap_or(span);
                Ok(Node::Once {
                    body,
                    span: Span::new(span.start, end_span.end, span.line, span.col),
                })
            }
            "error" => {
                let raw_field = Self::require_non_empty_args(name, args, span)?;
                let body = self.parse_until(&StopCondition::ErrorBlock)?;
                let close = self.advance();
                let end_span = close.map(|t| t.span).unwrap_or(span);
                Ok(Node::ErrorBlock {
                    field: Self::strip_outer_quotes(raw_field),
                    body,
                    span: Span::new(span.start, end_span.end, span.line, span.col),
                })
            }
            "fragment" => {
                let raw_name = Self::require_non_empty_args(name, args, span)?;
                let body = self.parse_until(&StopCondition::Fragment)?;
                let close = self.advance();
                let end_span = close.map(|t| t.span).unwrap_or(span);
                Ok(Node::Fragment {
                    name: Self::strip_outer_quotes(raw_name),
                    body,
                    span: Span::new(span.start, end_span.end, span.line, span.col),
                })
            }
            _ => Ok(Node::InlineDirective { name, args, span }),
        }
    }

    fn parse_conditional(
        &mut self,
        first_kind: ConditionalKind,
        expected_end: &'static str,
        name: &'a str,
        args: Option<&'a str>,
        require_args: bool,
        start_span: Span,
    ) -> Result<Node<'a>, BladeError> {
        let cond = if require_args {
            Some(Self::require_non_empty_args(name, args, start_span)?)
        } else {
            args.map(str::trim).filter(|s| !s.is_empty())
        };

        let expected_end_name = expected_end.trim_start_matches('@');
        let stop = StopCondition::Conditional {
            expected_end: expected_end_name,
        };

        let first_body = self.parse_until(&stop)?;
        let mut branches = vec![ConditionalBranch {
            kind: first_kind,
            condition: cond,
            body: first_body,
            span: start_span,
        }];
        let mut else_body = None;

        loop {
            let next = self
                .peek()
                .ok_or_else(|| Self::unclosed_error(&stop, start_span))?;
            let next_span = next.span;
            match &next.kind {
                TokenKind::Directive {
                    name: "elseif",
                    args: ei_args,
                } => {
                    if else_body.is_some() {
                        return Err(BladeError::new(
                            BladeErrorKind::UnexpectedClosingDirective,
                            next_span,
                            "`@elseif` tidak boleh muncul setelah `@else`.",
                        ));
                    }
                    let ei_args = *ei_args;
                    self.advance();
                    let ei_cond = Self::require_non_empty_args("elseif", ei_args, next_span)?;
                    let body = self.parse_until(&stop)?;
                    branches.push(ConditionalBranch {
                        kind: ConditionalKind::ElseIf,
                        condition: Some(ei_cond),
                        body,
                        span: next_span,
                    });
                }
                TokenKind::Directive { name: "else", .. } => {
                    if else_body.is_some() {
                        return Err(BladeError::new(
                            BladeErrorKind::UnexpectedClosingDirective,
                            next_span,
                            "Duplikat `@else` dalam satu blok kondisional.",
                        ));
                    }
                    self.advance();
                    else_body = Some(self.parse_until(&stop)?);
                }
                TokenKind::Directive { name: end_name, .. }
                    if *end_name == "endif" || *end_name == expected_end_name =>
                {
                    self.advance();
                    return Ok(Node::If {
                        branches,
                        else_body,
                        span: Span::new(
                            start_span.start,
                            next_span.end,
                            start_span.line,
                            start_span.col,
                        ),
                    });
                }
                _ => {
                    return Err(Self::unclosed_error(&stop, start_span));
                }
            }
        }
    }

    fn parse_forelse(&mut self, args: Option<&'a str>, span: Span) -> Result<Node<'a>, BladeError> {
        let expr = Self::require_non_empty_args("forelse", args, span)?;
        let body = self.parse_until(&StopCondition::ForElse { in_empty: false })?;

        let mut empty_body = None;
        if let Some(tok) = self.peek()
            && matches!(tok.kind, TokenKind::Directive { name: "empty", .. })
        {
            self.advance();
            empty_body = Some(self.parse_until(&StopCondition::ForElse { in_empty: true })?);
        }

        let close = self.advance();
        let end_span = close.map(|t| t.span).unwrap_or(span);
        Ok(Node::ForEach {
            expr,
            body,
            empty_body,
            is_forelse: true,
            span: Span::new(span.start, end_span.end, span.line, span.col),
        })
    }

    fn parse_switch(&mut self, args: Option<&'a str>, span: Span) -> Result<Node<'a>, BladeError> {
        let expr = Self::require_non_empty_args("switch", args, span)?;
        let mut cases = Vec::new();
        let mut default_body = None;

        // Lewati whitespace/komentar di antara @switch(...) dan @case/@default pertama
        let leading = self.parse_until(&StopCondition::Switch)?;
        for node in leading {
            match node {
                Node::Comment { .. } => {}
                Node::Text { text, span: tspan } if text.trim().is_empty() => {
                    let _ = tspan;
                }
                other => {
                    return Err(BladeError::new(
                        BladeErrorKind::InvalidSwitchStructure,
                        Self::node_span(&other),
                        "Di dalam `@switch`, hanya komentar atau whitespace yang boleh berada sebelum `@case` pertama.",
                    ));
                }
            }
        }

        loop {
            let tok = self
                .peek()
                .ok_or_else(|| Self::unclosed_error(&StopCondition::Switch, span))?;
            let tok_span = tok.span;
            match &tok.kind {
                TokenKind::Directive {
                    name: "case",
                    args: c_args,
                } => {
                    let c_args = *c_args;
                    self.advance();
                    let val = Self::require_non_empty_args("case", c_args, tok_span)?;
                    let body = self.parse_until(&StopCondition::Switch)?;
                    if matches!(
                        self.peek().map(|t| &t.kind),
                        Some(TokenKind::Directive { name: "break", .. })
                    ) {
                        self.advance();
                        let trailing = self.parse_until(&StopCondition::Switch)?;
                        Self::ensure_only_ws_or_comment(&trailing)?;
                    }
                    cases.push(SwitchCase {
                        value: Self::strip_outer_quotes(val),
                        body,
                        span: tok_span,
                    });
                }
                TokenKind::Directive {
                    name: "default", ..
                } => {
                    if default_body.is_some() {
                        return Err(BladeError::new(
                            BladeErrorKind::InvalidSwitchStructure,
                            tok_span,
                            "Duplikat `@default` di dalam `@switch`.",
                        ));
                    }
                    self.advance();
                    let body = self.parse_until(&StopCondition::Switch)?;
                    if matches!(
                        self.peek().map(|t| &t.kind),
                        Some(TokenKind::Directive { name: "break", .. })
                    ) {
                        self.advance();
                        let trailing = self.parse_until(&StopCondition::Switch)?;
                        Self::ensure_only_ws_or_comment(&trailing)?;
                    }
                    default_body = Some(body);
                }
                TokenKind::Directive {
                    name: "endswitch", ..
                } => {
                    self.advance();
                    return Ok(Node::Switch {
                        expr,
                        cases,
                        default_body,
                        span: Span::new(span.start, tok_span.end, span.line, span.col),
                    });
                }
                _ => {
                    return Err(BladeError::new(
                        BladeErrorKind::InvalidSwitchStructure,
                        tok_span,
                        "Struktur `@switch` tidak valid; mengharapkan `@case`, `@default`, atau `@endswitch`.",
                    ));
                }
            }
        }
    }

    fn ensure_only_ws_or_comment(nodes: &[Node<'a>]) -> Result<(), BladeError> {
        for node in nodes {
            match node {
                Node::Comment { .. } => {}
                Node::Text { text, .. } if text.trim().is_empty() => {}
                other => {
                    return Err(BladeError::new(
                        BladeErrorKind::InvalidSwitchStructure,
                        Self::node_span(other),
                        "Konten tidak terduga setelah `@break` di dalam `@switch`.",
                    ));
                }
            }
        }
        Ok(())
    }

    fn parse_section(&mut self, args: Option<&'a str>, span: Span) -> Result<Node<'a>, BladeError> {
        let raw_args = Self::require_non_empty_args("section", args, span)?;

        // Cek bentuk inline: @section('title', 'Dashboard')
        if let Some((first, second)) = Self::split_top_level_comma(raw_args) {
            return Ok(Node::Section {
                name: Self::strip_outer_quotes(first),
                inline_value: Some(Self::strip_outer_quotes(second)),
                body: Vec::new(),
                span,
            });
        }

        let body = self.parse_until(&StopCondition::Section)?;
        let close = self.advance();
        let end_span = close.map(|t| t.span).unwrap_or(span);
        Ok(Node::Section {
            name: Self::strip_outer_quotes(raw_args),
            inline_value: None,
            body,
            span: Span::new(span.start, end_span.end, span.line, span.col),
        })
    }

    fn parse_component(
        &mut self,
        name: &'a str,
        raw_attrs: &'a str,
        self_closing: bool,
        span: Span,
    ) -> Result<Node<'a>, BladeError> {
        if self_closing {
            return Ok(Node::Component {
                name,
                raw_attrs,
                slots: Vec::new(),
                body: Vec::new(),
                self_closing: true,
                span,
            });
        }

        let stop = if name == "slot" || name.starts_with("slot:") {
            StopCondition::Slot
        } else {
            StopCondition::Component { name }
        };
        let raw_body = self.parse_until(&stop)?;
        let close = self.advance();
        let end_span = close.map(|t| t.span).unwrap_or(span);

        // Jika komponen yang baru di-parse adalah <x-slot:...>, tetap kembalikan sebagai Component atau dipisah ke slots pada parent
        let mut slots = Vec::new();
        let mut body = Vec::with_capacity(raw_body.len());

        for node in raw_body {
            match node {
                Node::Component {
                    name: child_name,
                    raw_attrs: child_attrs,
                    body: child_body,
                    span: child_span,
                    ..
                } if child_name == "slot" || child_name.starts_with("slot:") => {
                    let slot_name = if let Some(s) = child_name.strip_prefix("slot:") {
                        s
                    } else {
                        Self::extract_attr_name(child_attrs).unwrap_or("default")
                    };
                    slots.push(ComponentSlot {
                        name: slot_name,
                        body: child_body,
                        span: child_span,
                    });
                }
                other => body.push(other),
            }
        }

        Ok(Node::Component {
            name,
            raw_attrs,
            slots,
            body,
            self_closing: false,
            span: Span::new(span.start, end_span.end, span.line, span.col),
        })
    }

    fn extract_attr_name(raw_attrs: &'a str) -> Option<&'a str> {
        let pos = raw_attrs.find("name=")?;
        let rest = raw_attrs[pos + 5..].trim_start();
        let quote = rest.bytes().next()?;
        if quote == b'\'' || quote == b'"' {
            let end = rest[1..].find(quote as char)?;
            Some(&rest[1..1 + end])
        } else {
            None
        }
    }

    fn split_top_level_comma(s: &'a str) -> Option<(&'a str, &'a str)> {
        let mut in_single = false;
        let mut in_double = false;
        let mut escaped = false;
        let mut paren_depth = 0usize;

        for (i, ch) in s.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            match ch {
                '\\' if in_single || in_double => escaped = true,
                '\'' if !in_double => in_single = !in_single,
                '"' if !in_single => in_double = !in_double,
                '(' if !in_single && !in_double => paren_depth += 1,
                ')' if !in_single && !in_double && paren_depth > 0 => paren_depth -= 1,
                ',' if !in_single && !in_double && paren_depth == 0 => {
                    return Some((&s[..i], &s[i + 1..]));
                }
                _ => {}
            }
        }
        None
    }

    fn node_span(node: &Node<'_>) -> Span {
        match node {
            Node::Text { span, .. }
            | Node::Comment { span, .. }
            | Node::Echo { span, .. }
            | Node::If { span, .. }
            | Node::ForEach { span, .. }
            | Node::For { span, .. }
            | Node::Switch { span, .. }
            | Node::Section { span, .. }
            | Node::StackOp { span, .. }
            | Node::Once { span, .. }
            | Node::ErrorBlock { span, .. }
            | Node::Fragment { span, .. }
            | Node::InlineDirective { span, .. }
            | Node::Component { span, .. } => *span,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parser_nested_if_inside_foreach() {
        let src = r#"
@foreach($users as $user)
    @if($user.active)
        <span>{{ $user.name }}</span>
    @elseif($user.pending)
        <span>Pending</span>
    @else
        <span>Inactive</span>
    @endif
@endforeach
"#;
        let ast = parse(src).expect("valid nested AST");
        let foreach_node = ast
            .nodes
            .iter()
            .find(|n| matches!(n, Node::ForEach { .. }))
            .expect("ForEach node");

        match foreach_node {
            Node::ForEach {
                expr,
                body,
                is_forelse,
                ..
            } => {
                assert_eq!(*expr, "$users as $user");
                assert!(!is_forelse);
                let if_node = body
                    .iter()
                    .find(|n| matches!(n, Node::If { .. }))
                    .expect("nested If node");
                match if_node {
                    Node::If {
                        branches,
                        else_body,
                        ..
                    } => {
                        assert_eq!(branches.len(), 2);
                        assert_eq!(branches[0].kind, ConditionalKind::If);
                        assert_eq!(branches[1].kind, ConditionalKind::ElseIf);
                        assert!(else_body.is_some());
                    }
                    _ => unreachable!(),
                }
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn test_parser_forelse_switch_section_and_components() {
        let src = r#"
@section('title', 'Beranda')
@forelse($items as $item)
    @switch($item.status)
        @case('ok')
            <x-badge type="success" />
            @break
        @default
            <span>Lainnya</span>
    @endswitch
@empty
    <x-card title="Kosong"><x-slot:header>Info</x-slot>Tidak ada data</x-card>
@endforelse
"#;
        let ast = parse(src).expect("valid complex AST");

        assert!(ast.nodes.iter().any(|n| matches!(
            n,
            Node::Section {
                name: "title",
                inline_value: Some("Beranda"),
                ..
            }
        )));

        let forelse = ast
            .nodes
            .iter()
            .find(|n| {
                matches!(
                    n,
                    Node::ForEach {
                        is_forelse: true,
                        ..
                    }
                )
            })
            .expect("ForElse");
        if let Node::ForEach {
            body, empty_body, ..
        } = forelse
        {
            assert!(body.iter().any(|n| matches!(n, Node::Switch { .. })));
            let empty_nodes = empty_body.as_ref().expect("empty branch");
            let card = empty_nodes
                .iter()
                .find(|n| matches!(n, Node::Component { name: "card", .. }))
                .expect("card component");
            if let Node::Component { slots, body, .. } = card {
                assert_eq!(slots.len(), 1);
                assert_eq!(slots[0].name, "header");
                assert!(body.iter().any(|n| matches!(
                    n,
                    Node::Text {
                        text: "Tidak ada data",
                        ..
                    }
                )));
            }
        }
    }

    #[test]
    fn test_parser_invalid_nesting_and_unclosed_blocks_return_errors() {
        // 1. Unclosed @foreach
        let err1 = parse("@foreach($a as $b)\n<p>{{ $b }}</p>").unwrap_err();
        assert_eq!(err1.kind, BladeErrorKind::UnclosedDirectiveBlock);

        // 2. Mismatched closing directive
        let err2 = parse("@if($ok)\n<p>OK</p>\n@endforeach").unwrap_err();
        assert_eq!(err2.kind, BladeErrorKind::MismatchedClosingDirective);
        assert_eq!(err2.span.unwrap().line, 3);

        // 3. Unexpected closing directive
        let err3 = parse("<p>Hi</p>\n@endif").unwrap_err();
        assert_eq!(err3.kind, BladeErrorKind::UnexpectedClosingDirective);
        assert_eq!(err3.span.unwrap().line, 2);

        // 4. Empty condition
        let err4 = parse("@if()\n<p>x</p>\n@endif").unwrap_err();
        assert_eq!(err4.kind, BladeErrorKind::EmptyDirectiveCondition);

        // 5. @elseif after @else
        let err5 = parse("@if($a) A @else B @elseif($c) C @endif").unwrap_err();
        assert_eq!(err5.kind, BladeErrorKind::UnexpectedClosingDirective);

        // 6. Mismatched component closing tag
        let err6 = parse("<x-card>Hi</x-alert>").unwrap_err();
        assert_eq!(err6.kind, BladeErrorKind::MismatchedClosingDirective);

        // 7. Invalid switch structure (text before first @case)
        let err7 = parse("@switch($x)\n<p>nyasar</p>\n@case(1) ok @endswitch").unwrap_err();
        assert_eq!(err7.kind, BladeErrorKind::InvalidSwitchStructure);
    }

    #[test]
    fn test_parser_never_panics_on_malformed_and_deep_inputs() {
        let corpus = [
            "",
            "{{",
            "}}",
            "{!!",
            "!!}",
            "{{--",
            "--}}",
            "@",
            "@if",
            "@if(",
            "@if('a",
            "@if(\"b",
            "@if($a)@else@else@endif",
            "@foreach($a)@endforeach@endforeach",
            "@forelse($a as $b)@empty@empty@endforelse",
            "@switch($a)@case(1)@default@default@endswitch",
            "<x->",
            "</x->",
            "<x-a attr='unclosed>",
            "<x-a><x-slot:h></x-a>",
            "😀@if('🔥'){{ '🚀' }}@endif🎉",
        ];

        // Uji seluruh korpus + semua prefix terpotong pada batas char UTF-8
        for sample in corpus {
            for (idx, _) in sample.char_indices() {
                let _ = parse(&sample[..idx]);
            }
            let _ = parse(sample);
        }

        // Uji nesting dalam (40 tingkat @if)
        let mut deep = String::new();
        for _ in 0..40 {
            deep.push_str("@if($ok)");
        }
        deep.push_str("<span>ok</span>");
        for _ in 0..40 {
            deep.push_str("@endif");
        }
        assert!(parse(&deep).is_ok());
    }
}
