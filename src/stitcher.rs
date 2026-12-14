//! Stitcher in-comment language: comment scanner, lexer, recursive-descent parser,
//! block structure analyzer, and expression evaluator.
//!
//! Faithfully mirrors the ANTLR4 grammar from `stonecutter/intellij-plugin`.

use std::collections::BTreeMap;

use crate::project::{StonecutterProject, VersionNode};
use crate::version::{Comparator, Version};

/// Byte offset span `[start, end)` in the host document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    pub fn contains(self, offset: usize) -> bool {
        offset >= self.start && offset <= self.end
    }
}

/// Which kind of Stitcher directive marker opens the comment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectiveKind {
    /// `?` condition
    Condition,
    /// `$` swap
    Swap,
    /// `~` replacement
    Replacement,
}

/// Style of the enclosing host comment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommentStyle {
    SlashLine,     // //
    SlashBlock,    // /* ... */
    HashLine,      // #
    DashLine,      // --
    XmlBlock,      // <!-- ... -->
}

/// A Stitcher comment found inside a host document.
#[derive(Clone, Debug)]
pub struct StitcherComment {
    pub kind: DirectiveKind,
    pub style: CommentStyle,
    /// Full comment span including comment delimiters (e.g. `//? >=1.21 {`).
    pub full_span: Span,
    /// Span of the Stitcher body starting at `?`, `$`, or `~`.
    pub body_span: Span,
    /// 0-based start line in the host document.
    pub line: u32,
    /// Lexed tokens (spans are absolute byte offsets in the host document).
    pub tokens: Vec<Token>,
    /// Parsed AST (best-effort even if there are errors).
    pub definition: Option<Definition>,
    /// Lex/parse diagnostics for this comment.
    pub errors: Vec<ParseError>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    pub span: Span,
    pub message: String,
    pub code: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    CondMark,
    SwapMark,
    ReplMark,

    ScopeOpen,
    ScopeClose,
    ScopeLookup,
    ScopeAs,

    If,
    Elif,
    Else,

    LParen,
    RParen,
    Comma,
    Plus,
    Underscore,

    CompMajor,
    CompMinor,
    CompEqual,
    CompNotEqual,
    CompMore,
    CompGrMore,
    CompLess,
    CompGrLess,

    OpAssign,
    OpNot,
    OpAnd,
    OpOr,
    OpDir,

    Version,
    Identifier,
    Quoted,
    Comment,
    BadChar,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScopeOpener {
    Closed(Span),
    Lookup { span: Span, plus: bool, target: Option<(String, Span)> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Definition {
    Condition(ConditionDef),
    Swap(SwapDef),
    Replacement(ReplacementDef),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConditionDef {
    Opener {
        expr: ConditionExpr,
        scope: Option<ScopeOpener>,
    },
    Extension {
        has_close: bool,
        expr: ConditionExpr,
        scope: Option<ScopeOpener>,
    },
    Else {
        has_close: bool,
        scope: Option<ScopeOpener>,
    },
    Closer {
        span: Span,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SwapDef {
    Identifier {
        name: String,
        name_span: Span,
        args: Vec<(String, Span)>,
        scope: Option<ScopeOpener>,
    },
    Local {
        branches: Vec<(ConditionExpr, (String, Span))>,
        fallback: (String, Span),
        scope: Option<ScopeOpener>,
    },
    Closer {
        span: Span,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplacementDef {
    Toggle {
        entries: Vec<ReplacementToggle>,
    },
    Local {
        expr: ConditionExpr,
        entries: Vec<((String, Span), (String, Span))>,
        scope: Option<ScopeOpener>,
        named: Option<(String, Span)>,
    },
    Closer {
        span: Span,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplacementToggle {
    pub negated: bool,
    pub name: String,
    pub name_span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConditionExpr {
    Constant {
        name: String,
        span: Span,
    },
    Assignment {
        target: Option<(String, Span)>,
        predicates: Vec<VersionPredicate>,
        span: Span,
    },
    UnaryNot {
        inner: Box<ConditionExpr>,
        span: Span,
    },
    Group {
        inner: Box<ConditionExpr>,
        span: Span,
    },
    Binary {
        op: BinaryOp,
        op_span: Span,
        left: Box<ConditionExpr>,
        right: Box<ConditionExpr>,
        span: Span,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryOp {
    And,
    Or,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VersionPredicate {
    Semantic {
        comparator: Comparator,
        version: String,
        span: Span,
        version_span: Span,
    },
    String {
        comparator: Comparator,
        value: String,
        span: Span,
        value_span: Span,
    },
}

/// Scans a host document and parses all Stitcher comments.
pub fn scan_document(text: &str, language: &str) -> Vec<StitcherComment> {
    let raw_comments = find_raw_comments(text, language);
    let mut result = Vec::new();

    for rc in raw_comments {
        let body = &text[rc.body_span.start..rc.body_span.end];
        let kind = match body.as_bytes().first() {
            Some(b'?') => DirectiveKind::Condition,
            Some(b'$') => DirectiveKind::Swap,
            Some(b'~') => DirectiveKind::Replacement,
            _ => continue,
        };
        let (tokens, mut errors) = lex_stitcher(body, rc.body_span.start);
        let (definition, parse_errors) = parse_stitcher(&tokens, rc.body_span);
        errors.extend(parse_errors);
        result.push(StitcherComment {
            kind,
            style: rc.style,
            full_span: rc.full_span,
            body_span: rc.body_span,
            line: rc.line,
            tokens,
            definition,
            errors,
        });
    }

    result
}

struct RawComment {
    style: CommentStyle,
    full_span: Span,
    body_span: Span,
    line: u32,
}

fn find_raw_comments(text: &str, language: &str) -> Vec<RawComment> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut out = Vec::new();
    let mut i = 0;
    let mut line: u32 = 0;

    let allow_hash = matches!(
        language,
        "yaml" | "yml" | "toml" | "properties" | "python" | "sh" | "bash" | "shell" | "dockerfile" | "makefile" | ""
    );
    let allow_xml = matches!(language, "xml" | "html" | "xhtml" | "svg" | "markdown" | "");
    let allow_dash = matches!(language, "sql" | "lua" | "haskell");

    let mut in_double = false;
    let mut in_single = false;

    while i < len {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            in_double = false;
            in_single = false;
            i += 1;
            continue;
        }

        // Skip string literals on the same line
        if in_double {
            if b == b'\\' && i + 1 < len {
                i += 2;
            } else {
                if b == b'"' {
                    in_double = false;
                }
                i += 1;
            }
            continue;
        }
        if in_single {
            if b == b'\\' && i + 1 < len {
                i += 2;
            } else {
                if b == b'\'' {
                    in_single = false;
                }
                i += 1;
            }
            continue;
        }

        if b == b'"' {
            in_double = true;
            i += 1;
            continue;
        }
        if b == b'\'' {
            in_single = true;
            i += 1;
            continue;
        }

        // C-style line comment: //
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            let start = i;
            let body_start = i + 2;
            let mut end = body_start;
            while end < len && bytes[end] != b'\n' && bytes[end] != b'\r' {
                end += 1;
            }
            if is_stitcher_prefix(bytes, body_start, end) {
                out.push(RawComment {
                    style: CommentStyle::SlashLine,
                    full_span: Span::new(start, end),
                    body_span: Span::new(body_start, end),
                    line,
                });
            }
            i = end;
            continue;
        }

        // C-style block comment: /* ... */
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            let start = i;
            let start_line = line;
            let body_start = i + 2;
            let mut cur = body_start;
            let mut body_end = len;
            let mut full_end = len;
            while cur + 1 < len {
                if bytes[cur] == b'\n' {
                    line += 1;
                }
                if bytes[cur] == b'*' && bytes[cur + 1] == b'/' {
                    body_end = cur;
                    full_end = cur + 2;
                    break;
                }
                cur += 1;
            }
            if is_stitcher_prefix(bytes, body_start, body_end) {
                out.push(RawComment {
                    style: CommentStyle::SlashBlock,
                    full_span: Span::new(start, full_end),
                    body_span: Span::new(body_start, body_end),
                    line: start_line,
                });
            }
            i = full_end;
            continue;
        }

        // Hash line comment: #
        if allow_hash && b == b'#' {
            let start = i;
            let body_start = i + 1;
            let mut end = body_start;
            while end < len && bytes[end] != b'\n' && bytes[end] != b'\r' {
                end += 1;
            }
            if is_stitcher_prefix(bytes, body_start, end) {
                out.push(RawComment {
                    style: CommentStyle::HashLine,
                    full_span: Span::new(start, end),
                    body_span: Span::new(body_start, end),
                    line,
                });
            }
            i = end;
            continue;
        }

        // Dash line comment: --
        if allow_dash && b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            let start = i;
            let body_start = i + 2;
            let mut end = body_start;
            while end < len && bytes[end] != b'\n' && bytes[end] != b'\r' {
                end += 1;
            }
            if is_stitcher_prefix(bytes, body_start, end) {
                out.push(RawComment {
                    style: CommentStyle::DashLine,
                    full_span: Span::new(start, end),
                    body_span: Span::new(body_start, end),
                    line,
                });
            }
            i = end;
            continue;
        }

        // XML block comment: <!-- ... -->
        if allow_xml && b == b'<' && i + 3 < len && &bytes[i..i + 4] == b"<!--" {
            let start = i;
            let start_line = line;
            let body_start = i + 4;
            let mut cur = body_start;
            let mut body_end = len;
            let mut full_end = len;
            while cur + 2 < len {
                if bytes[cur] == b'\n' {
                    line += 1;
                }
                if &bytes[cur..cur + 3] == b"-->" {
                    body_end = cur;
                    full_end = cur + 3;
                    break;
                }
                cur += 1;
            }
            if is_stitcher_prefix(bytes, body_start, body_end) {
                out.push(RawComment {
                    style: CommentStyle::XmlBlock,
                    full_span: Span::new(start, full_end),
                    body_span: Span::new(body_start, body_end),
                    line: start_line,
                });
            }
            i = full_end;
            continue;
        }

        i += 1;
    }

    out
}

fn is_stitcher_prefix(bytes: &[u8], start: usize, end: usize) -> bool {
    if start >= end {
        return false;
    }
    let first = bytes[start];
    if !matches!(first, b'?' | b'$' | b'~') {
        return false;
    }
    // Avoid false positives on `//???` or `//~~~` divider comments
    if start + 1 < end && bytes[start + 1] == first {
        return false;
    }
    // Must have some non-whitespace content after the marker
    bytes[start + 1..end].iter().any(|b| !b.is_ascii_whitespace())
}

/// Lexes a Stitcher comment body (starting with `?`, `$`, or `~`) into tokens.
pub fn lex_stitcher(body: &str, base_offset: usize) -> (Vec<Token>, Vec<ParseError>) {
    let bytes = body.as_bytes();
    let len = bytes.len();
    let mut tokens = Vec::new();
    let mut errors = Vec::new();
    if len == 0 {
        return (tokens, errors);
    }

    let first_kind = match bytes[0] {
        b'?' => TokenKind::CondMark,
        b'$' => TokenKind::SwapMark,
        b'~' => TokenKind::ReplMark,
        _ => return (tokens, errors),
    };
    tokens.push(Token {
        kind: first_kind,
        span: Span::new(base_offset, base_offset + 1),
        text: body[..1].to_string(),
    });

    let mut i = 1;
    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }

        // Inline Stitcher comment: * ... *
        if b == b'*' {
            let start = i;
            i += 1;
            let mut closed = false;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else if bytes[i] == b'*' {
                    i += 1;
                    closed = true;
                    break;
                } else {
                    i += 1;
                }
            }
            let span = Span::new(base_offset + start, base_offset + i);
            if !closed {
                errors.push(ParseError {
                    span,
                    message: "Unterminated Stitcher inline comment (expected `*`)".into(),
                    code: "unterminated-comment",
                });
            }
            tokens.push(Token { kind: TokenKind::Comment, span, text: body[start..i].to_string() });
            continue;
        }

        // Quoted literal: '...'
        if b == b'\'' {
            let start = i;
            i += 1;
            let mut closed = false;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else if bytes[i] == b'\'' {
                    i += 1;
                    closed = true;
                    break;
                } else {
                    i += 1;
                }
            }
            let span = Span::new(base_offset + start, base_offset + i);
            if !closed {
                errors.push(ParseError {
                    span,
                    message: "Unterminated quoted literal (expected `'`)".into(),
                    code: "unterminated-literal",
                });
            }
            tokens.push(Token { kind: TokenKind::Quoted, span, text: body[start..i].to_string() });
            continue;
        }

        // Two-char operators
        if i + 1 < len {
            let pair = &bytes[i..i + 2];
            let two = match pair {
                b">>" => Some(TokenKind::ScopeLookup),
                b"!=" => Some(TokenKind::CompNotEqual),
                b">=" => Some(TokenKind::CompGrMore),
                b"<=" => Some(TokenKind::CompGrLess),
                b"&&" => Some(TokenKind::OpAnd),
                b"||" => Some(TokenKind::OpOr),
                b"->" => Some(TokenKind::OpDir),
                _ => None,
            };
            if let Some(kind) = two {
                tokens.push(Token {
                    kind,
                    span: Span::new(base_offset + i, base_offset + i + 2),
                    text: body[i..i + 2].to_string(),
                });
                i += 2;
                continue;
            }
        }

        // Single-char operators & delimiters
        let single = match b {
            b'{' => Some(TokenKind::ScopeOpen),
            b'}' => Some(TokenKind::ScopeClose),
            b'(' => Some(TokenKind::LParen),
            b')' => Some(TokenKind::RParen),
            b',' => Some(TokenKind::Comma),
            b'+' => Some(TokenKind::Plus),
            b'^' => Some(TokenKind::CompMajor),
            b'~' => Some(TokenKind::CompMinor),
            b'=' => Some(TokenKind::CompEqual),
            b'>' => Some(TokenKind::CompMore),
            b'<' => Some(TokenKind::CompLess),
            b':' => Some(TokenKind::OpAssign),
            b'!' => Some(TokenKind::OpNot),
            _ => None,
        };
        if let Some(kind) = single {
            tokens.push(Token {
                kind,
                span: Span::new(base_offset + i, base_offset + i + 1),
                text: body[i..i + 1].to_string(),
            });
            i += 1;
            continue;
        }

        // Version literal: starts with digit
        if b.is_ascii_digit() {
            let start = i;
            // NUM ('.' NUM)*
            while i < len && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            // Optional -* or -META(.META)*
            if i < len && bytes[i] == b'-' {
                if i + 1 < len && bytes[i + 1] == b'*' {
                    i += 2;
                } else {
                    i += 1;
                    while i < len
                        && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-' || bytes[i] == b'_' || bytes[i] == b'.')
                    {
                        i += 1;
                    }
                }
            }
            // Optional +META(.META)*
            if i < len && bytes[i] == b'+' {
                i += 1;
                while i < len
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-' || bytes[i] == b'_' || bytes[i] == b'.')
                {
                    i += 1;
                }
            }
            let text = body[start..i].to_string();
            let span = Span::new(base_offset + start, base_offset + i);
            tokens.push(Token { kind: TokenKind::Version, span, text });
            continue;
        }

        // Identifier or keyword
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-') {
                i += 1;
            }
            let word = &body[start..i];
            let kind = match word {
                "if" => TokenKind::If,
                "elif" => TokenKind::Elif,
                "else" => TokenKind::Else,
                "as" => TokenKind::ScopeAs,
                "_" => TokenKind::Underscore,
                _ => TokenKind::Identifier,
            };
            tokens.push(Token {
                kind,
                span: Span::new(base_offset + start, base_offset + i),
                text: word.to_string(),
            });
            continue;
        }

        // Unexpected character
        let start = i;
        i += 1;
        let span = Span::new(base_offset + start, base_offset + i);
        errors.push(ParseError {
            span,
            message: format!("Unexpected character `{}` in Stitcher directive", b as char),
            code: "syntax-error",
        });
        tokens.push(Token { kind: TokenKind::BadChar, span, text: body[start..i].to_string() });
    }

    (tokens, errors)
}

struct Parser<'a> {
    tokens: Vec<&'a Token>,
    pos: usize,
    errors: Vec<ParseError>,
    body_span: Span,
}

impl<'a> Parser<'a> {
    fn new(tokens: &'a [Token], body_span: Span) -> Self {
        let filtered = tokens
            .iter()
            .filter(|t| !matches!(t.kind, TokenKind::Comment | TokenKind::BadChar))
            .collect();
        Self { tokens: filtered, pos: 0, errors: Vec::new(), body_span }
    }

    fn peek(&self) -> Option<&'a Token> {
        self.tokens.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<&'a Token> {
        self.tokens.get(self.pos + offset).copied()
    }

    fn bump(&mut self) -> Option<&'a Token> {
        let tok = self.tokens.get(self.pos).copied();
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    fn eat(&mut self, kind: TokenKind) -> Option<&'a Token> {
        if self.peek().is_some_and(|t| t.kind == kind) {
            self.bump()
        } else {
            None
        }
    }

    fn error(&mut self, span: Span, msg: impl Into<String>, code: &'static str) {
        self.errors.push(ParseError { span, message: msg.into(), code });
    }

    fn parse_definition(&mut self) -> Option<Definition> {
        let mark = self.bump()?;
        let def = match mark.kind {
            TokenKind::CondMark => self.parse_condition().map(Definition::Condition),
            TokenKind::SwapMark => self.parse_swap().map(Definition::Swap),
            TokenKind::ReplMark => self.parse_replacement().map(Definition::Replacement),
            _ => None,
        };
        if let Some(extra) = self.peek() {
            self.error(
                extra.span,
                format!("Unexpected trailing token `{}` in Stitcher directive", extra.text),
                "syntax-error",
            );
        }
        def
    }

    fn parse_condition(&mut self) -> Option<ConditionDef> {
        let Some(tok) = self.peek() else {
            self.error(self.body_span, "Expected condition expression after `?`", "syntax-error");
            return None;
        };

        // Closer or extension starting with `}`
        if tok.kind == TokenKind::ScopeClose {
            let close = self.bump().unwrap();
            if self.peek().is_none() {
                return Some(ConditionDef::Closer { span: close.span });
            }
            let has_else = self.eat_else_sugar();
            // `?} else {` or `?} else`
            if has_else && self.is_at_scope_or_end() {
                let scope = self.parse_scope_opener();
                return Some(ConditionDef::Else { has_close: true, scope });
            }
            let expr = self.parse_expr()?;
            let scope = self.parse_scope_opener();
            return Some(ConditionDef::Extension { has_close: true, expr, scope });
        }

        // `elif ...` or `else if ...` or `else {`
        if matches!(tok.kind, TokenKind::Elif | TokenKind::Else) {
            self.eat_else_sugar();
            if self.is_at_scope_or_end() {
                let scope = self.parse_scope_opener();
                return Some(ConditionDef::Else { has_close: false, scope });
            }
            let expr = self.parse_expr()?;
            let scope = self.parse_scope_opener();
            return Some(ConditionDef::Extension { has_close: false, expr, scope });
        }

        // Optional `if` sugar
        self.eat(TokenKind::If);
        let expr = self.parse_expr()?;
        let scope = self.parse_scope_opener();
        Some(ConditionDef::Opener { expr, scope })
    }

    fn eat_else_sugar(&mut self) -> bool {
        if self.eat(TokenKind::Elif).is_some() {
            true
        } else if self.eat(TokenKind::Else).is_some() {
            self.eat(TokenKind::If);
            true
        } else {
            false
        }
    }

    fn is_at_scope_or_end(&self) -> bool {
        matches!(
            self.peek().map(|t| t.kind),
            None | Some(TokenKind::ScopeOpen) | Some(TokenKind::ScopeLookup)
        )
    }

    fn parse_scope_opener(&mut self) -> Option<ScopeOpener> {
        let tok = self.peek()?;
        match tok.kind {
            TokenKind::ScopeOpen => {
                let t = self.bump().unwrap();
                Some(ScopeOpener::Closed(t.span))
            }
            TokenKind::ScopeLookup => {
                let t = self.bump().unwrap();
                let plus = self.eat(TokenKind::Plus).is_some();
                let target = self.parse_literal();
                Some(ScopeOpener::Lookup { span: t.span, plus, target })
            }
            _ => None,
        }
    }

    fn parse_literal(&mut self) -> Option<(String, Span)> {
        let tok = self.peek()?;
        match tok.kind {
            TokenKind::Identifier => {
                let t = self.bump().unwrap();
                Some((t.text.clone(), t.span))
            }
            TokenKind::Quoted => {
                let t = self.bump().unwrap();
                let inner = unquote_literal(&t.text);
                Some((inner, t.span))
            }
            _ => None,
        }
    }

    fn parse_swap(&mut self) -> Option<SwapDef> {
        let Some(tok) = self.peek() else {
            self.error(self.body_span, "Expected swap identifier or `if` after `$`", "syntax-error");
            return None;
        };
        if tok.kind == TokenKind::ScopeClose {
            let close = self.bump().unwrap();
            return Some(SwapDef::Closer { span: close.span });
        }
        if tok.kind == TokenKind::If {
            // Local swap: if <expr> <lit> (elif <expr> <lit>)* else <lit> <scope>?
            self.bump();
            let first_expr = self.parse_expr()?;
            let first_lit = match self.parse_literal() {
                Some(l) => l,
                None => {
                    self.error(self.body_span, "Expected replacement literal in local swap", "syntax-error");
                    return None;
                }
            };
            let mut branches = vec![(first_expr, first_lit)];
            let mut fallback = None;
            while let Some(t) = self.peek() {
                if t.kind == TokenKind::Elif
                    || (t.kind == TokenKind::Else
                        && self.peek_at(1).is_some_and(|n| n.kind == TokenKind::If))
                {
                    self.eat_else_sugar();
                    let expr = self.parse_expr()?;
                    let lit = self.parse_literal()?;
                    branches.push((expr, lit));
                } else if t.kind == TokenKind::Else {
                    self.bump();
                    fallback = self.parse_literal();
                    break;
                } else {
                    break;
                }
            }
            let Some(fb) = fallback else {
                self.error(self.body_span, "Local swap requires an `else <literal>` fallback", "syntax-error");
                return None;
            };
            let scope = self.parse_scope_opener();
            return Some(SwapDef::Local { branches, fallback: fb, scope });
        }

        if tok.kind == TokenKind::Identifier {
            let id = self.bump().unwrap();
            let mut args = Vec::new();
            while let Some(lit) = self.parse_literal() {
                args.push(lit);
                self.eat(TokenKind::Comma);
            }
            let scope = self.parse_scope_opener();
            return Some(SwapDef::Identifier {
                name: id.text.clone(),
                name_span: id.span,
                args,
                scope,
            });
        }

        self.error(tok.span, format!("Unexpected token `{}` in swap directive", tok.text), "syntax-error");
        None
    }

    fn parse_replacement(&mut self) -> Option<ReplacementDef> {
        let Some(tok) = self.peek() else {
            self.error(self.body_span, "Expected replacement identifier or `if` after `~`", "syntax-error");
            return None;
        };
        if tok.kind == TokenKind::ScopeClose {
            let close = self.bump().unwrap();
            return Some(ReplacementDef::Closer { span: close.span });
        }
        if tok.kind == TokenKind::If {
            self.bump();
            let expr = self.parse_expr()?;
            let mut entries = Vec::new();
            while let Some(lhs) = self.parse_literal() {
                if self.eat(TokenKind::OpDir).is_none() {
                    self.error(lhs.1, "Expected `->` in replacement entry", "syntax-error");
                    break;
                }
                let Some(rhs) = self.parse_literal() else {
                    self.error(self.body_span, "Expected target literal after `->`", "syntax-error");
                    break;
                };
                entries.push((lhs, rhs));
                self.eat(TokenKind::Comma);
            }
            if entries.is_empty() {
                self.error(self.body_span, "Local replacement requires at least one `'from' -> 'to'` entry", "empty-replacement");
            }
            let mut scope = None;
            let mut named = None;
            if self.eat(TokenKind::ScopeAs).is_some() {
                if let Some(id) = self.peek()
                    && matches!(id.kind, TokenKind::Identifier | TokenKind::Underscore)
                {
                    let t = self.bump().unwrap();
                    named = Some((t.text.clone(), t.span));
                }
            } else {
                scope = self.parse_scope_opener();
            }
            return Some(ReplacementDef::Local { expr, entries, scope, named });
        }

        // Toggle replacements: (!? ID ,?)+
        let mut entries = Vec::new();
        while let Some(t) = self.peek() {
            let negated = self.eat(TokenKind::OpNot).is_some();
            if let Some(id) = self.eat(TokenKind::Identifier) {
                entries.push(ReplacementToggle {
                    negated,
                    name: id.text.clone(),
                    name_span: id.span,
                });
                self.eat(TokenKind::Comma);
            } else {
                self.error(t.span, format!("Expected replacement identifier, found `{}`", t.text), "syntax-error");
                break;
            }
        }
        Some(ReplacementDef::Toggle { entries })
    }

    fn parse_expr(&mut self) -> Option<ConditionExpr> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Option<ConditionExpr> {
        let mut left = self.parse_and()?;
        while let Some(op) = self.eat(TokenKind::OpOr) {
            let right = self.parse_and()?;
            let span = Span::new(left.span().start, right.span().end);
            left = ConditionExpr::Binary {
                op: BinaryOp::Or,
                op_span: op.span,
                left: Box::new(left),
                right: Box::new(right),
                span,
            };
        }
        Some(left)
    }

    fn parse_and(&mut self) -> Option<ConditionExpr> {
        let mut left = self.parse_unary()?;
        while let Some(op) = self.eat(TokenKind::OpAnd) {
            let right = self.parse_unary()?;
            let span = Span::new(left.span().start, right.span().end);
            left = ConditionExpr::Binary {
                op: BinaryOp::And,
                op_span: op.span,
                left: Box::new(left),
                right: Box::new(right),
                span,
            };
        }
        Some(left)
    }

    fn parse_unary(&mut self) -> Option<ConditionExpr> {
        if let Some(not_tok) = self.eat(TokenKind::OpNot) {
            let inner = self.parse_unary()?;
            let span = Span::new(not_tok.span.start, inner.span().end);
            return Some(ConditionExpr::UnaryNot { inner: Box::new(inner), span });
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Option<ConditionExpr> {
        let tok = self.peek()?;
        match tok.kind {
            TokenKind::LParen => {
                let open = self.bump().unwrap();
                let inner = self.parse_expr()?;
                let end = if let Some(close) = self.eat(TokenKind::RParen) {
                    close.span.end
                } else {
                    self.error(open.span, "Unclosed parenthesis `(` in Stitcher expression", "syntax-error");
                    inner.span().end
                };
                Some(ConditionExpr::Group { inner: Box::new(inner), span: Span::new(open.span.start, end) })
            }
            TokenKind::Identifier => {
                // Either `target: predicate+` or a bare constant `fabric`
                if self.peek_at(1).is_some_and(|n| n.kind == TokenKind::OpAssign) {
                    let target = self.bump().unwrap();
                    self.bump(); // consume `:`
                    let predicates = self.parse_predicates();
                    if predicates.is_empty() {
                        self.error(
                            target.span,
                            format!("Expected version predicate after `{}:`", target.text),
                            "syntax-error",
                        );
                        return None;
                    }
                    let end = predicates.last().unwrap().span().end;
                    Some(ConditionExpr::Assignment {
                        target: Some((target.text.clone(), target.span)),
                        predicates,
                        span: Span::new(target.span.start, end),
                    })
                } else {
                    let id = self.bump().unwrap();
                    Some(ConditionExpr::Constant { name: id.text.clone(), span: id.span })
                }
            }
            kind if is_predicate_start(kind) => {
                let predicates = self.parse_predicates();
                if predicates.is_empty() {
                    self.error(tok.span, format!("Expected version predicate at `{}`", tok.text), "syntax-error");
                    return None;
                }
                let span = Span::new(predicates.first().unwrap().span().start, predicates.last().unwrap().span().end);
                Some(ConditionExpr::Assignment { target: None, predicates, span })
            }
            _ => {
                self.error(tok.span, format!("Unexpected token `{}` in condition expression", tok.text), "syntax-error");
                None
            }
        }
    }

    fn parse_predicates(&mut self) -> Vec<VersionPredicate> {
        let mut preds = Vec::new();
        while let Some(tok) = self.peek() {
            if !is_predicate_start(tok.kind) {
                break;
            }
            let start = tok.span.start;
            let (comp, explicit_comp) = match tok.kind {
                TokenKind::CompEqual => (Comparator::Equal, true),
                TokenKind::CompNotEqual => (Comparator::NotEqual, true),
                TokenKind::CompMore => (Comparator::Greater, true),
                TokenKind::CompGrMore => (Comparator::GreaterEqual, true),
                TokenKind::CompLess => (Comparator::Less, true),
                TokenKind::CompGrLess => (Comparator::LessEqual, true),
                TokenKind::CompMajor => (Comparator::Major, true),
                TokenKind::CompMinor => (Comparator::Minor, true),
                TokenKind::Version => (Comparator::Equal, false),
                _ => break,
            };
            if explicit_comp {
                self.bump();
            }
            let Some(val) = self.peek() else {
                self.error(tok.span, "Expected version after comparator", "syntax-error");
                break;
            };
            match val.kind {
                TokenKind::Version => {
                    let v = self.bump().unwrap();
                    preds.push(VersionPredicate::Semantic {
                        comparator: comp,
                        version: v.text.clone(),
                        span: Span::new(start, v.span.end),
                        version_span: v.span,
                    });
                }
                TokenKind::Identifier if explicit_comp && !matches!(comp, Comparator::Major | Comparator::Minor) => {
                    let v = self.bump().unwrap();
                    preds.push(VersionPredicate::String {
                        comparator: comp,
                        value: v.text.clone(),
                        span: Span::new(start, v.span.end),
                        value_span: v.span,
                    });
                }
                _ => {
                    self.error(val.span, format!("Expected version literal, found `{}`", val.text), "syntax-error");
                    break;
                }
            }
        }
        preds
    }
}

fn is_predicate_start(kind: TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Version
            | TokenKind::CompEqual
            | TokenKind::CompNotEqual
            | TokenKind::CompMore
            | TokenKind::CompGrMore
            | TokenKind::CompLess
            | TokenKind::CompGrLess
            | TokenKind::CompMajor
            | TokenKind::CompMinor
    )
}

fn unquote_literal(s: &str) -> String {
    let trimmed = s.strip_prefix('\'').unwrap_or(s);
    let trimmed = trimmed.strip_suffix('\'').unwrap_or(trimmed);
    trimmed.replace("\\'", "'").replace("\\\\", "\\")
}

fn parse_stitcher(tokens: &[Token], body_span: Span) -> (Option<Definition>, Vec<ParseError>) {
    let mut parser = Parser::new(tokens, body_span);
    let def = parser.parse_definition();
    (def, parser.errors)
}

impl ConditionExpr {
    pub fn span(&self) -> Span {
        match self {
            ConditionExpr::Constant { span, .. }
            | ConditionExpr::Assignment { span, .. }
            | ConditionExpr::UnaryNot { span, .. }
            | ConditionExpr::Group { span, .. }
            | ConditionExpr::Binary { span, .. } => *span,
        }
    }
}

impl VersionPredicate {
    pub fn span(&self) -> Span {
        match self {
            VersionPredicate::Semantic { span, .. } | VersionPredicate::String { span, .. } => *span,
        }
    }
}

/// Three-valued evaluation result for Stitcher expressions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvalValue {
    True,
    False,
    Unknown,
}

impl EvalValue {
    pub fn not(self) -> Self {
        match self {
            EvalValue::True => EvalValue::False,
            EvalValue::False => EvalValue::True,
            EvalValue::Unknown => EvalValue::Unknown,
        }
    }

    pub fn and(self, other: Self) -> Self {
        match (self, other) {
            (EvalValue::False, _) | (_, EvalValue::False) => EvalValue::False,
            (EvalValue::True, EvalValue::True) => EvalValue::True,
            _ => EvalValue::Unknown,
        }
    }

    pub fn or(self, other: Self) -> Self {
        match (self, other) {
            (EvalValue::True, _) | (_, EvalValue::True) => EvalValue::True,
            (EvalValue::False, EvalValue::False) => EvalValue::False,
            _ => EvalValue::Unknown,
        }
    }
}

/// Evaluates a condition expression against concrete constants and targets maps.
pub fn evaluate_expr(
    expr: &ConditionExpr,
    constants: &BTreeMap<String, bool>,
    targets: &BTreeMap<String, String>,
    implicit_target: &str,
) -> EvalValue {
    match expr {
        ConditionExpr::Constant { name, .. } => match constants.get(name) {
            Some(true) => EvalValue::True,
            Some(false) => EvalValue::False,
            None => EvalValue::Unknown,
        },
        ConditionExpr::Assignment { target, predicates, .. } => {
            let target_name = target.as_ref().map(|(n, _)| n.as_str()).unwrap_or(implicit_target);
            let Some(actual_str) = targets.get(target_name).or_else(|| {
                if target.is_none() {
                    targets.get("minecraft")
                } else {
                    None
                }
            }) else {
                return EvalValue::Unknown;
            };
            let actual_ver = Version::parse(actual_str).ok();
            let mut acc = EvalValue::True;
            for pred in predicates {
                let res = match pred {
                    VersionPredicate::Semantic { comparator, version, .. } => {
                        match (&actual_ver, Version::parse(version).ok()) {
                            (Some(a), Some(t)) => {
                                if comparator.evaluate_version(a, &t) {
                                    EvalValue::True
                                } else {
                                    EvalValue::False
                                }
                            }
                            _ => EvalValue::Unknown,
                        }
                    }
                    VersionPredicate::String { comparator, value, .. } => {
                        if comparator.evaluate_string(actual_str, value) {
                            EvalValue::True
                        } else {
                            EvalValue::False
                        }
                    }
                };
                acc = acc.and(res);
            }
            acc
        }
        ConditionExpr::UnaryNot { inner, .. } => evaluate_expr(inner, constants, targets, implicit_target).not(),
        ConditionExpr::Group { inner, .. } => evaluate_expr(inner, constants, targets, implicit_target),
        ConditionExpr::Binary { op, left, right, .. } => {
            let l = evaluate_expr(left, constants, targets, implicit_target);
            let r = evaluate_expr(right, constants, targets, implicit_target);
            match op {
                BinaryOp::And => l.and(r),
                BinaryOp::Or => l.or(r),
            }
        }
    }
}

/// Evaluates an expression for a specific `VersionNode` in a `StonecutterProject`.
pub fn evaluate_for_node(expr: &ConditionExpr, sc: &StonecutterProject, node: &VersionNode) -> EvalValue {
    let constants = sc.effective_constants(node);
    let targets = sc.effective_targets(node);
    evaluate_expr(expr, &constants, &targets, &sc.implicit_target)
}

/// Branch coverage info for a condition comment in a document.
#[derive(Clone, Debug)]
pub struct BranchCoverage {
    /// Comment index in the scanned comments list.
    pub comment_index: usize,
    /// Project version names that take this branch.
    pub taken: Vec<String>,
    /// Whether any version's result was `Unknown`.
    pub undecided: bool,
    /// Whether this branch is active for the project's currently active version.
    pub active_taken: Option<bool>,
}

/// Block pairing information for `{ ... }` scopes in a document.
#[derive(Clone, Debug)]
pub struct ScopeBlock {
    pub open_comment: usize,
    pub close_comment: usize,
    pub start_line: u32,
    pub end_line: u32,
}

/// Document-level analysis of Stitcher blocks and branch coverage.
#[derive(Clone, Debug, Default)]
pub struct DocumentAnalysis {
    pub blocks: Vec<ScopeBlock>,
    pub unclosed_opens: Vec<usize>,
    pub unmatched_closes: Vec<usize>,
    pub coverage: Vec<BranchCoverage>,
}

/// Analyzes scope matching and branch version coverage across all Stitcher comments in a document.
pub fn analyze_document(comments: &[StitcherComment], sc: Option<&StonecutterProject>) -> DocumentAnalysis {
    let mut analysis = DocumentAnalysis::default();
    let mut open_stack: Vec<(usize, DirectiveKind)> = Vec::new();

    // Track active `if/elif/else` chain: remaining versions not yet claimed by earlier branches.
    let all_versions: Vec<&VersionNode> = sc.map(|p| p.versions.iter().collect()).unwrap_or_default();
    let active_proj = sc.and_then(|p| p.active_node()).map(|n| n.project.as_str());

    // Stack of remaining versions for nested/chained conditions
    let mut chain_remaining: Option<Vec<usize>> = None;

    for (idx, comment) in comments.iter().enumerate() {
        let Some(ref def) = comment.definition else {
            continue;
        };

        // 1. Scope stack tracking
        let (closes_prev, opens_new) = match def {
            Definition::Condition(ConditionDef::Opener { scope, .. }) => {
                (false, matches!(scope, Some(ScopeOpener::Closed(_))))
            }
            Definition::Condition(ConditionDef::Extension { has_close, scope, .. }) => {
                (*has_close, matches!(scope, Some(ScopeOpener::Closed(_))))
            }
            Definition::Condition(ConditionDef::Else { has_close, scope }) => {
                (*has_close, matches!(scope, Some(ScopeOpener::Closed(_))))
            }
            Definition::Condition(ConditionDef::Closer { .. }) => (true, false),
            Definition::Swap(SwapDef::Identifier { scope, .. })
            | Definition::Swap(SwapDef::Local { scope, .. }) => {
                (false, matches!(scope, Some(ScopeOpener::Closed(_))))
            }
            Definition::Swap(SwapDef::Closer { .. }) => (true, false),
            Definition::Replacement(ReplacementDef::Local { scope, .. }) => {
                (false, matches!(scope, Some(ScopeOpener::Closed(_))))
            }
            Definition::Replacement(ReplacementDef::Closer { .. }) => (true, false),
            Definition::Replacement(ReplacementDef::Toggle { .. }) => (false, false),
        };

        if closes_prev {
            if let Some((open_idx, _)) = open_stack.pop() {
                analysis.blocks.push(ScopeBlock {
                    open_comment: open_idx,
                    close_comment: idx,
                    start_line: comments[open_idx].line,
                    end_line: comment.line,
                });
            } else {
                analysis.unmatched_closes.push(idx);
            }
        }
        if opens_new {
            open_stack.push((idx, comment.kind));
        }

        // 2. Branch coverage tracking for Condition directives
        if let (Some(project), Definition::Condition(cond)) = (sc, def) {
            if all_versions.is_empty() {
                continue;
            }
            match cond {
                ConditionDef::Opener { expr, .. } => {
                    let mut taken = Vec::new();
                    let mut remaining = Vec::new();
                    let mut undecided = false;
                    let mut active_taken = None;
                    for (vi, node) in all_versions.iter().enumerate() {
                        match evaluate_for_node(expr, project, node) {
                            EvalValue::True => {
                                taken.push(node.project.clone());
                                if active_proj == Some(node.project.as_str()) {
                                    active_taken = Some(true);
                                }
                            }
                            EvalValue::False => {
                                remaining.push(vi);
                                if active_proj == Some(node.project.as_str()) {
                                    active_taken = Some(false);
                                }
                            }
                            EvalValue::Unknown => {
                                undecided = true;
                                remaining.push(vi);
                            }
                        }
                    }
                    chain_remaining = Some(remaining);
                    analysis.coverage.push(BranchCoverage {
                        comment_index: idx,
                        taken,
                        undecided,
                        active_taken,
                    });
                }
                ConditionDef::Extension { expr, .. } => {
                    let pool: Vec<usize> = chain_remaining
                        .take()
                        .unwrap_or_else(|| (0..all_versions.len()).collect());
                    let mut taken = Vec::new();
                    let mut remaining = Vec::new();
                    let mut undecided = false;
                    let mut active_taken = Some(false);
                    for vi in pool {
                        let node = all_versions[vi];
                        match evaluate_for_node(expr, project, node) {
                            EvalValue::True => {
                                taken.push(node.project.clone());
                                if active_proj == Some(node.project.as_str()) {
                                    active_taken = Some(true);
                                }
                            }
                            EvalValue::False => {
                                remaining.push(vi);
                            }
                            EvalValue::Unknown => {
                                undecided = true;
                                remaining.push(vi);
                                if active_proj == Some(node.project.as_str()) {
                                    active_taken = None;
                                }
                            }
                        }
                    }
                    chain_remaining = Some(remaining);
                    analysis.coverage.push(BranchCoverage {
                        comment_index: idx,
                        taken,
                        undecided,
                        active_taken,
                    });
                }
                ConditionDef::Else { .. } => {
                    let pool: Vec<usize> = chain_remaining
                        .take()
                        .unwrap_or_else(|| (0..all_versions.len()).collect());
                    let taken: Vec<String> = pool.iter().map(|&vi| all_versions[vi].project.clone()).collect();
                    let active_taken = active_proj.map(|ap| taken.iter().any(|t| t == ap));
                    analysis.coverage.push(BranchCoverage {
                        comment_index: idx,
                        taken,
                        undecided: false,
                        active_taken,
                    });
                }
                ConditionDef::Closer { .. } => {
                    chain_remaining = None;
                }
            }
        }
    }

    for (open_idx, _) in open_stack {
        analysis.unclosed_opens.push(open_idx);
    }

    analysis
}
