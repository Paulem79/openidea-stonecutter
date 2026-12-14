//! Editor intelligence for Stonecutter & Stitcher:
//! semantic tokens, diagnostics, completion, hover, inlay hints,
//! code actions, go-to-definition, line markers, folding, highlights,
//! gutter actions, and rename.

use openidea_plugin::hover::Hover;
use openidea_plugin::inlay_hints::{InlayHint, InlayKind};
use openidea_plugin::language_features::{FoldRange, GutterAction, Highlight};
use openidea_plugin::providers::{CodeAction, CompletionItem, CompletionKind, Document, LineMarker, PrepareRename};
use openidea_plugin::semantic_tokens::{SemanticToken, TokenKind as SemKind, TokenModifier};
use openidea_plugin::{Diagnostic, Location, Position, Range, Severity, TextEdit, text};

use crate::project::{StonecutterProject, is_valid_identifier};
use crate::stitcher::{
    self, ConditionDef, ConditionExpr, Definition, DirectiveKind, ReplacementDef, ScopeOpener, Span, SwapDef,
    TokenKind, VersionPredicate,
};
use crate::version::Version;

fn span_to_range(doc_text: &str, span: Span) -> Range {
    Range::new(text::position(doc_text, span.start), text::position(doc_text, span.end))
}

/// Computes LSP-style semantic tokens for all Stitcher comments in `doc`.
pub fn semantic_tokens(doc: &Document) -> Vec<SemanticToken> {
    let comments = stitcher::scan_document(&doc.text, &doc.language);
    let mut out = Vec::new();

    for comment in &comments {
        for tok in &comment.tokens {
            let (kind, modifier) = match tok.kind {
                TokenKind::CondMark | TokenKind::SwapMark | TokenKind::ReplMark => {
                    (SemKind::Decorator, Some(TokenModifier::Declaration))
                }
                TokenKind::If | TokenKind::Elif | TokenKind::Else | TokenKind::ScopeAs => (SemKind::Keyword, None),
                TokenKind::CompMajor
                | TokenKind::CompMinor
                | TokenKind::CompEqual
                | TokenKind::CompNotEqual
                | TokenKind::CompMore
                | TokenKind::CompGrMore
                | TokenKind::CompLess
                | TokenKind::CompGrLess
                | TokenKind::OpAssign
                | TokenKind::OpNot
                | TokenKind::OpAnd
                | TokenKind::OpOr
                | TokenKind::OpDir
                | TokenKind::ScopeLookup
                | TokenKind::Plus => (SemKind::Operator, None),
                TokenKind::Version => (SemKind::Number, None),
                TokenKind::Quoted => (SemKind::String, None),
                TokenKind::Comment => (SemKind::Comment, None),
                TokenKind::Identifier => match comment.kind {
                    DirectiveKind::Condition => (SemKind::EnumMember, Some(TokenModifier::Readonly)),
                    DirectiveKind::Swap => (SemKind::Function, None),
                    DirectiveKind::Replacement => (SemKind::Macro, None),
                },
                TokenKind::ScopeOpen | TokenKind::ScopeClose => (SemKind::Modifier, None),
                TokenKind::LParen | TokenKind::RParen | TokenKind::Comma | TokenKind::Underscore => {
                    (SemKind::Operator, None)
                }
                TokenKind::BadChar => continue,
            };
            let range = span_to_range(&doc.text, tok.span);
            // Semantic tokens must stay on a single line.
            if range.start.line != range.end.line {
                continue;
            }
            let mut st = SemanticToken::new(range, kind);
            if let Some(m) = modifier {
                st = st.modifier(m);
            }
            out.push(st);
        }
    }

    out
}

/// Computes diagnostics for Stitcher comments and Stonecutter Gradle controller files.
pub fn diagnostics(doc: &Document, sc: Option<&StonecutterProject>) -> Vec<Diagnostic> {
    let mut out = Vec::new();

    // 1. Check `stonecutter.gradle[.kts]` active version consistency
    if is_controller_file(&doc.path) {
        if let Some(project) = sc {
            if let (Some(active), Some(loc)) = (&project.active, &project.active_location) {
                if !project.versions.is_empty() && !project.versions.iter().any(|v| &v.project == active) {
                    out.push(
                        Diagnostic::new(
                            loc.range,
                            Severity::Error,
                            format!(
                                "Unknown active Stonecutter version `{active}`. Configured versions: {}",
                                project
                                    .versions
                                    .iter()
                                    .map(|v| v.project.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ),
                        )
                        .code("unknown-active-version"),
                    );
                } else if let Some(ref vcs) = project.vcs
                    && vcs != active
                {
                    out.push(
                        Diagnostic::new(
                            loc.range,
                            Severity::Info,
                            format!("Active Stonecutter version `{active}` differs from VCS version `{vcs}`"),
                        )
                        .code("outdated-active-version"),
                    );
                }
            }
        }
    }

    // 2. Scan and validate Stitcher comments
    let comments = stitcher::scan_document(&doc.text, &doc.language);
    if comments.is_empty() {
        return out;
    }

    let analysis = stitcher::analyze_document(&comments, sc);

    for (idx, comment) in comments.iter().enumerate() {
        // Lex/parse errors
        for err in &comment.errors {
            out.push(
                Diagnostic::new(span_to_range(&doc.text, err.span), Severity::Error, &err.message).code(err.code),
            );
        }

        // Semantic checks on AST
        if let Some(ref def) = comment.definition {
            check_definition(doc, def, sc, &mut out);
        }

        // Scope balance checks
        if analysis.unclosed_opens.contains(&idx) {
            out.push(
                Diagnostic::new(
                    span_to_range(&doc.text, comment.body_span),
                    Severity::Error,
                    "Unclosed Stonecutter scope `{` — missing matching closing comment (e.g. `//?}`)",
                )
                .code("layout-structure"),
            );
        }
        if analysis.unmatched_closes.contains(&idx) {
            out.push(
                Diagnostic::new(
                    span_to_range(&doc.text, comment.body_span),
                    Severity::Error,
                    "Unmatched Stonecutter scope closer `}` — no open `{` block to close",
                )
                .code("layout-structure"),
            );
        }
    }

    // Branch coverage inspections (dead branch / always-true branch)
    if let Some(project) = sc
        && project.versions.len() >= 2
    {
        for cov in &analysis.coverage {
            if cov.undecided {
                continue;
            }
            let comment = &comments[cov.comment_index];
            if cov.taken.is_empty() {
                let mut d = Diagnostic::new(
                    span_to_range(&doc.text, comment.body_span),
                    Severity::Warning,
                    "Dead Stonecutter branch: condition is never true for any configured project version",
                )
                .code("dead-branch");
                d.unnecessary = true;
                out.push(d);
            } else if cov.taken.len() == project.versions.len()
                && matches!(comment.definition, Some(Definition::Condition(ConditionDef::Opener { .. })))
            {
                out.push(
                    Diagnostic::new(
                        span_to_range(&doc.text, comment.body_span),
                        Severity::Hint,
                        "Stonecutter condition is always true for all configured project versions",
                    )
                    .code("always-true-branch"),
                );
            }
        }
    }

    out
}

fn check_definition(
    doc: &Document,
    def: &Definition,
    sc: Option<&StonecutterProject>,
    out: &mut Vec<Diagnostic>,
) {
    match def {
        Definition::Condition(cond) => match cond {
            ConditionDef::Opener { expr, .. } | ConditionDef::Extension { expr, .. } => {
                check_expr(doc, expr, sc, out);
            }
            ConditionDef::Else { .. } | ConditionDef::Closer { .. } => {}
        },
        Definition::Swap(swap) => match swap {
            SwapDef::Identifier { name, name_span, .. } => {
                if !is_valid_identifier(name) {
                    out.push(
                        Diagnostic::new(
                            span_to_range(&doc.text, *name_span),
                            Severity::Warning,
                            format!("Invalid swap identifier `{name}`"),
                        )
                        .code("invalid-identifier"),
                    );
                } else if let Some(project) = sc
                    && !project.swaps.is_empty()
                    && !project.swaps.contains_key(name)
                {
                    out.push(
                        Diagnostic::new(
                            span_to_range(&doc.text, *name_span),
                            Severity::Warning,
                            format!("Unknown Stonecutter swap `{name}`"),
                        )
                        .code("unknown-swap"),
                    );
                }
            }
            SwapDef::Local { branches, .. } => {
                for (expr, _) in branches {
                    check_expr(doc, expr, sc, out);
                }
            }
            SwapDef::Closer { .. } => {}
        },
        Definition::Replacement(repl) => match repl {
            ReplacementDef::Toggle { entries } => {
                for entry in entries {
                    if let Some(project) = sc
                        && !project.replacements.is_empty()
                        && !project.replacements.contains_key(&entry.name)
                    {
                        out.push(
                            Diagnostic::new(
                                span_to_range(&doc.text, entry.name_span),
                                Severity::Warning,
                                format!("Unknown Stonecutter replacement `{}`", entry.name),
                            )
                            .code("unknown-replacement"),
                        );
                    }
                }
            }
            ReplacementDef::Local { expr, .. } => {
                check_expr(doc, expr, sc, out);
            }
            ReplacementDef::Closer { .. } => {}
        },
    }
}

fn check_expr(
    doc: &Document,
    expr: &ConditionExpr,
    sc: Option<&StonecutterProject>,
    out: &mut Vec<Diagnostic>,
) {
    match expr {
        ConditionExpr::Constant { name, span } => {
            if let Some(project) = sc
                && !project.constants.is_empty()
                && !project.constants.contains_key(name)
            {
                out.push(
                    Diagnostic::new(
                        span_to_range(&doc.text, *span),
                        Severity::Warning,
                        format!("Unknown Stonecutter constant `{name}`"),
                    )
                    .code("unknown-constant"),
                );
            }
        }
        ConditionExpr::Assignment { target, predicates, .. } => {
            if let Some((name, tspan)) = target {
                if let Some(project) = sc
                    && !project.targets.is_empty()
                    && !project.targets.contains_key(name)
                    && name != "minecraft"
                    && name != &project.implicit_target
                {
                    out.push(
                        Diagnostic::new(
                            span_to_range(&doc.text, *tspan),
                            Severity::Warning,
                            format!("Unknown Stonecutter dependency target `{name}`"),
                        )
                        .code("unknown-dependency"),
                    );
                }
            }
            for pred in predicates {
                if let VersionPredicate::Semantic { version, version_span, .. } = pred {
                    if let Err(err) = Version::parse(version) {
                        out.push(
                            Diagnostic::new(
                                span_to_range(&doc.text, *version_span),
                                Severity::Error,
                                format!("Invalid version string `{version}`: {err}"),
                            )
                            .code("invalid-version-string"),
                        );
                    }
                }
            }
        }
        ConditionExpr::UnaryNot { inner, .. } | ConditionExpr::Group { inner, .. } => {
            check_expr(doc, inner, sc, out);
        }
        ConditionExpr::Binary { left, right, .. } => {
            check_expr(doc, left, sc, out);
            check_expr(doc, right, sc, out);
        }
    }
}

/// Provides completion items inside Stitcher comments and Stonecutter Gradle scripts.
pub fn completion(doc: &Document, at: Position, sc: Option<&StonecutterProject>) -> Vec<CompletionItem> {
    let Some(offset) = text::offset(&doc.text, at) else {
        return Vec::new();
    };

    // 1. Inside `stonecutter.gradle[.kts]` active string
    if is_controller_file(&doc.path) {
        if let Some(project) = sc {
            let line_text = doc.text.lines().nth(at.line as usize).unwrap_or("");
            if line_text.contains("active") {
                return project
                    .versions
                    .iter()
                    .map(|v| {
                        let mut item = CompletionItem::new(&v.project, CompletionKind::Value);
                        item.detail = Some(format!("Stonecutter version ({})", v.version));
                        item
                    })
                    .collect();
            }
        }
    }

    // 2. Check if caret is inside a Stitcher comment
    let comments = stitcher::scan_document(&doc.text, &doc.language);
    if let Some(comment) = comments.iter().find(|c| c.full_span.contains(offset)) {
        let mut items = Vec::new();
        let before = &doc.text[comment.body_span.start..offset.min(comment.body_span.end)];

        match comment.kind {
            DirectiveKind::Condition => {
                // Keywords
                for (kw, detail) in [
                    ("if", "Condition keyword"),
                    ("elif", "Else-if branch"),
                    ("else", "Fallback branch"),
                ] {
                    let mut item = CompletionItem::new(kw, CompletionKind::Keyword);
                    item.detail = Some(detail.into());
                    items.push(item);
                }

                // Comparators
                for (op, detail) in [
                    (">=", "Greater than or equal"),
                    ("<=", "Less than or equal"),
                    (">", "Greater than"),
                    ("<", "Less than"),
                    ("=", "Exact version match"),
                    ("!=", "Not equal"),
                    ("^", "Major-compatible semver range"),
                    ("~", "Minor-compatible semver range"),
                ] {
                    let mut item = CompletionItem::new(op, CompletionKind::Operator);
                    item.detail = Some(detail.into());
                    items.push(item);
                }

                if let Some(project) = sc {
                    // Project versions
                    for v in &project.versions {
                        let mut item = CompletionItem::new(&v.version, CompletionKind::Value);
                        item.detail = Some(format!("Project version ({})", v.project));
                        items.push(item);
                    }

                    // Constants (unless immediately after a comparator or `:`)
                    let expecting_ver = before.trim_end().ends_with(['>', '<', '=', '^', '~', ':']);
                    if !expecting_ver {
                        for (name, val) in &project.constants {
                            let mut item = CompletionItem::new(name, CompletionKind::Constant);
                            item.detail = Some(format!("Constant = {val}"));
                            items.push(item);
                        }
                        for (name, ver) in &project.targets {
                            let mut item = CompletionItem::new(&format!("{name}:"), CompletionKind::Property);
                            item.detail = Some(format!("Dependency ({ver})"));
                            items.push(item);
                        }
                    }
                }
            }
            DirectiveKind::Swap => {
                let mut local = CompletionItem::new("if", CompletionKind::Snippet);
                local.insert_text = "if ${1:>=1.21} '${2:new}' else '${3:old}'$0".into();
                local.snippet = true;
                local.detail = Some("Local conditional swap".into());
                items.push(local);

                if let Some(project) = sc {
                    for (name, val) in &project.swaps {
                        let mut item = CompletionItem::new(name, CompletionKind::Function);
                        item.detail = Some(format!("Swap → {val}"));
                        items.push(item);
                    }
                }
            }
            DirectiveKind::Replacement => {
                let mut local = CompletionItem::new("if", CompletionKind::Snippet);
                local.insert_text = "if ${1:>=1.21} '${2:from}' -> '${3:to}'$0".into();
                local.snippet = true;
                local.detail = Some("Local conditional replacement".into());
                items.push(local);

                if let Some(project) = sc {
                    for (name, desc) in &project.replacements {
                        let mut item = CompletionItem::new(name, CompletionKind::Variable);
                        item.detail = Some(if desc.is_empty() {
                            "Stonecutter replacement".into()
                        } else {
                            format!("Replacement: {desc}")
                        });
                        items.push(item);
                    }
                }
            }
        }
        return items;
    }

    // 3. Offer Stitcher comment snippets when the user just typed `//?`, `//$`, `//~`
    let line_start = doc.text[..offset].rfind('\n').map(|p| p + 1).unwrap_or(0);
    let prefix = doc.text[line_start..offset].trim();
    if prefix == "//?" || prefix == "#?" || prefix == "/*?" {
        let mut cond = CompletionItem::new("if >=version { ... }", CompletionKind::Snippet);
        cond.insert_text = " if >=${1:1.21} {\n$0\n//?}".into();
        cond.snippet = true;
        cond.detail = Some("Stonecutter condition block".into());

        let mut single = CompletionItem::new(">=version", CompletionKind::Snippet);
        single.insert_text = " >=${1:1.21}$0".into();
        single.snippet = true;
        single.detail = Some("Stonecutter single-line condition".into());

        return vec![cond, single];
    }

    Vec::new()
}

/// Hover documentation for Stitcher expressions, constants, targets, swaps, and branch coverage.
pub fn hover(doc: &Document, at: Position, sc: Option<&StonecutterProject>) -> Option<Hover> {
    let offset = text::offset(&doc.text, at)?;
    let comments = stitcher::scan_document(&doc.text, &doc.language);
    let (idx, comment) = comments.iter().enumerate().find(|(_, c)| c.full_span.contains(offset))?;
    let analysis = stitcher::analyze_document(&comments, sc);

    // Check if hovering over a specific token inside the comment
    if let Some(tok) = comment.tokens.iter().find(|t| t.span.contains(offset)) {
        if let Some(project) = sc {
            if tok.kind == TokenKind::Identifier {
                if let Some(&val) = project.constants.get(&tok.text) {
                    let md = format!(
                        "**Stonecutter Constant** `{}`\n\nActive value: `{}`",
                        tok.text, val
                    );
                    return Some(Hover::new(md).range(span_to_range(&doc.text, tok.span)));
                }
                if let Some(ver) = project.targets.get(&tok.text) {
                    let md = format!(
                        "**Stonecutter Dependency** `{}`\n\nActive version: `{}`",
                        tok.text, ver
                    );
                    return Some(Hover::new(md).range(span_to_range(&doc.text, tok.span)));
                }
                if let Some(swap) = project.swaps.get(&tok.text) {
                    let md = format!("**Stonecutter Swap** `{}`\n\n```text\n{}\n```", tok.text, swap);
                    return Some(Hover::new(md).range(span_to_range(&doc.text, tok.span)));
                }
                if let Some(repl) = project.replacements.get(&tok.text) {
                    let md = format!("**Stonecutter Replacement** `{}`\n\n{}", tok.text, repl);
                    return Some(Hover::new(md).range(span_to_range(&doc.text, tok.span)));
                }
            }
        }
    }

    // Fallback: summarize the whole Stitcher directive & branch coverage
    let mut lines = Vec::new();
    match comment.kind {
        DirectiveKind::Condition => lines.push("**Stonecutter Condition**".to_string()),
        DirectiveKind::Swap => lines.push("**Stonecutter Swap**".to_string()),
        DirectiveKind::Replacement => lines.push("**Stonecutter Replacement**".to_string()),
    }

    if let Some(cov) = analysis.coverage.iter().find(|c| c.comment_index == idx) {
        if let Some(active) = cov.active_taken {
            let active_ver = sc.and_then(|p| p.active.as_deref()).unwrap_or("active");
            lines.push(format!(
                "State for `{active_ver}`: **{}**",
                if active { "Active (true)" } else { "Inactive (false)" }
            ));
        }
        if cov.undecided {
            lines.push("Branch coverage: *undecided (unknown identifier)*".to_string());
        } else if cov.taken.is_empty() {
            lines.push("Matches versions: **none (dead branch)**".to_string());
        } else {
            lines.push(format!("Matches versions: `{}`", cov.taken.join("`, `")));
        }
    }

    Some(Hover::new(lines.join("\n\n")).range(span_to_range(&doc.text, comment.body_span)))
}

/// Provides inlay hints for resolved constant/dependency values and matching branch versions.
pub fn inlay_hints(doc: &Document, visible: Range, sc: Option<&StonecutterProject>) -> Vec<InlayHint> {
    let Some(project) = sc else {
        return Vec::new();
    };
    let comments = stitcher::scan_document(&doc.text, &doc.language);
    if comments.is_empty() {
        return Vec::new();
    }

    let analysis = stitcher::analyze_document(&comments, Some(project));
    let mut hints = Vec::new();

    for (idx, comment) in comments.iter().enumerate() {
        if comment.line < visible.start.line || comment.line > visible.end.line {
            continue;
        }

        // 1. Constant & dependency target value hints (mirrors StitcherHintsProvider)
        if let Some(Definition::Condition(
            ConditionDef::Opener { expr, .. } | ConditionDef::Extension { expr, .. },
        )) = &comment.definition
        {
            collect_expr_inlays(&doc.text, expr, project, &mut hints);
        }

        // 2. Branch version coverage hint at end of condition comment (mirrors StitcherVersionHintsProvider)
        if let Some(cov) = analysis.coverage.iter().find(|c| c.comment_index == idx) {
            if !cov.undecided {
                let end_pos = text::position(&doc.text, comment.full_span.end);
                let label = if cov.taken.is_empty() {
                    "never".to_string()
                } else {
                    let joined = cov.taken.join(", ");
                    if joined.len() > 48 {
                        format!("{}…", &joined[..45])
                    } else {
                        joined
                    }
                };
                let tooltip = if cov.taken.is_empty() {
                    "Dead branch: matches no project versions".to_string()
                } else {
                    format!("Active for versions: {}", cov.taken.join(", "))
                };
                hints.push(
                    InlayHint::new(end_pos, label)
                        .kind(InlayKind::Other)
                        .tooltip(tooltip)
                        .padding_left(),
                );
            }
        }
    }

    hints
}

fn collect_expr_inlays(
    doc_text: &str,
    expr: &ConditionExpr,
    sc: &StonecutterProject,
    hints: &mut Vec<InlayHint>,
) {
    match expr {
        ConditionExpr::Constant { name, span } => {
            if let Some(&val) = sc.constants.get(name) {
                let pos = text::position(doc_text, span.end);
                hints.push(
                    InlayHint::new(pos, format!("({val})"))
                        .kind(InlayKind::Type)
                        .tooltip(format!("Stonecutter constant `{name}` = {val}"))
                        .padding_left(),
                );
            }
        }
        ConditionExpr::Assignment { target: Some((name, span)), .. } => {
            if let Some(ver) = sc.targets.get(name) {
                let pos = text::position(doc_text, span.end);
                hints.push(
                    InlayHint::new(pos, format!("({ver})"))
                        .kind(InlayKind::Type)
                        .tooltip(format!("Stonecutter dependency `{name}` = {ver}"))
                        .padding_left(),
                );
            }
        }
        ConditionExpr::Assignment { target: None, .. } => {}
        ConditionExpr::UnaryNot { inner, .. } | ConditionExpr::Group { inner, .. } => {
            collect_expr_inlays(doc_text, inner, sc, hints);
        }
        ConditionExpr::Binary { left, right, .. } => {
            collect_expr_inlays(doc_text, left, sc, hints);
            collect_expr_inlays(doc_text, right, sc, hints);
        }
    }
}

/// Provides quick fixes and Stitcher refactoring intentions.
pub fn code_actions(doc: &Document, selection: Range, sc: Option<&StonecutterProject>) -> Vec<CodeAction> {
    let Some(offset) = text::offset(&doc.text, selection.start) else {
        return Vec::new();
    };
    let comments = stitcher::scan_document(&doc.text, &doc.language);
    let Some((idx, comment)) = comments
        .iter()
        .enumerate()
        .find(|(_, c)| c.line == selection.start.line || c.full_span.contains(offset))
    else {
        return Vec::new();
    };

    let mut actions = Vec::new();
    let analysis = stitcher::analyze_document(&comments, sc);

    // 1. Flip `&&` <-> `||`
    for tok in &comment.tokens {
        if matches!(tok.kind, TokenKind::OpAnd | TokenKind::OpOr) {
            let (replacement, title) = if tok.kind == TokenKind::OpAnd {
                ("||", "Stonecutter: Replace `&&` with `||`")
            } else {
                ("&&", "Stonecutter: Replace `||` with `&&`")
            };
            actions.push(CodeAction {
                title: title.into(),
                kind: Some("refactor".into()),
                preferred: false,
                edits: vec![(
                    doc.path.clone(),
                    vec![TextEdit { range: span_to_range(&doc.text, tok.span), text: replacement.into() }],
                )],
                data: None,
            });
        }
    }

    // 2. Convert line-scope condition to closed `{ ... }` block scope (or remove `{`)
    if let Some(Definition::Condition(ConditionDef::Opener { scope, .. })) = &comment.definition {
        match scope {
            None => {
                let end_pos = text::position(&doc.text, comment.full_span.end);
                let line_start = doc.text[..comment.full_span.start]
                    .rfind('\n')
                    .map(|p| p + 1)
                    .unwrap_or(0);
                let indent: String = doc.text[line_start..comment.full_span.start]
                    .chars()
                    .take_while(|c| c.is_whitespace())
                    .collect();
                let closer = match comment.style {
                    stitcher::CommentStyle::SlashLine => format!("\n{indent}//?}}"),
                    stitcher::CommentStyle::HashLine => format!("\n{indent}#?}}"),
                    stitcher::CommentStyle::DashLine => format!("\n{indent}--?}}"),
                    stitcher::CommentStyle::SlashBlock => format!("\n{indent}/*?}}*/"),
                    stitcher::CommentStyle::XmlBlock => format!("\n{indent}<!--?}}-->"),
                };
                // Find end of next line to place the closer
                let next_line_end = doc.text[comment.full_span.end..]
                    .find('\n')
                    .map(|nl| {
                        let after_nl = comment.full_span.end + nl + 1;
                        doc.text[after_nl..]
                            .find('\n')
                            .map(|nl2| after_nl + nl2)
                            .unwrap_or(doc.text.len())
                    })
                    .unwrap_or(comment.full_span.end);
                let closer_pos = text::position(&doc.text, next_line_end);

                actions.push(CodeAction {
                    title: "Stonecutter: Convert to closed block scope `{ ... }`".into(),
                    kind: Some("refactor".into()),
                    preferred: false,
                    edits: vec![(
                        doc.path.clone(),
                        vec![
                            TextEdit { range: Range::new(end_pos, end_pos), text: " {".into() },
                            TextEdit { range: Range::new(closer_pos, closer_pos), text: closer },
                        ],
                    )],
                    data: None,
                });
            }
            Some(ScopeOpener::Closed(brace_span)) => {
                actions.push(CodeAction {
                    title: "Stonecutter: Convert to single-line scope (remove `{`)".into(),
                    kind: Some("refactor".into()),
                    preferred: false,
                    edits: vec![(
                        doc.path.clone(),
                        vec![TextEdit { range: span_to_range(&doc.text, *brace_span), text: String::new() }],
                    )],
                    data: None,
                });
            }
            _ => {}
        }
    }

    // 3. Remove dead branch comment
    if let Some(cov) = analysis.coverage.iter().find(|c| c.comment_index == idx) {
        if !cov.undecided && cov.taken.is_empty() {
            let line_start = doc.text[..comment.full_span.start]
                .rfind('\n')
                .map(|p| p + 1)
                .unwrap_or(0);
            let line_end = doc.text[comment.full_span.end..]
                .find('\n')
                .map(|nl| comment.full_span.end + nl + 1)
                .unwrap_or(doc.text.len());
            actions.push(CodeAction {
                title: "Stonecutter: Remove dead branch directive".into(),
                kind: Some("quickfix".into()),
                preferred: true,
                edits: vec![(
                    doc.path.clone(),
                    vec![TextEdit {
                        range: span_to_range(&doc.text, Span::new(line_start, line_end)),
                        text: String::new(),
                    }],
                )],
                data: None,
            });
        }
    }

    actions
}

/// Go-to-Definition from Stitcher identifiers and versions to Gradle script declarations.
pub fn definition(doc: &Document, at: Position, sc: Option<&StonecutterProject>) -> Vec<Location> {
    let Some(project) = sc else {
        return Vec::new();
    };
    let Some(offset) = text::offset(&doc.text, at) else {
        return Vec::new();
    };
    let comments = stitcher::scan_document(&doc.text, &doc.language);
    let Some(comment) = comments.iter().find(|c| c.full_span.contains(offset)) else {
        return Vec::new();
    };
    let Some(tok) = comment.tokens.iter().find(|t| t.span.contains(offset)) else {
        return Vec::new();
    };

    let mut locs = Vec::new();
    match tok.kind {
        TokenKind::Identifier => {
            for prefix in ["const:", "dep:", "swap:", "repl:"] {
                if let Some(loc) = project.decls.get(&format!("{prefix}{}", tok.text)) {
                    locs.push(loc.clone());
                }
            }
        }
        TokenKind::Version => {
            if let Some(loc) = project.decls.get(&format!("version:{}", tok.text)) {
                locs.push(loc.clone());
            } else if let Some(node) = project.versions.iter().find(|v| v.version == tok.text) {
                if let Some(ref loc) = node.decl {
                    locs.push(loc.clone());
                }
            }
        }
        _ => {}
    }

    locs
}

/// Line markers in `stonecutter.gradle[.kts]` for the active version directive.
pub fn line_markers(doc: &Document, sc: Option<&StonecutterProject>) -> Vec<LineMarker> {
    let Some(project) = sc else {
        return Vec::new();
    };
    if !is_controller_file(&doc.path) {
        return Vec::new();
    }
    let Some(loc) = &project.active_location else {
        return Vec::new();
    };
    let active = project.active.as_deref().unwrap_or("unknown");
    let target = project
        .versions
        .iter()
        .find(|v| v.project == active)
        .and_then(|v| v.decl.clone());
    vec![LineMarker {
        line: loc.range.start.line,
        icon: Some("icons/stonecutter.svg".into()),
        tooltip: format!("Stonecutter active version: {active}"),
        target,
    }]
}

/// Folding ranges for matched Stitcher `{ ... }` blocks.
pub fn folding(doc: &Document) -> Vec<FoldRange> {
    let comments = stitcher::scan_document(&doc.text, &doc.language);
    let analysis = stitcher::analyze_document(&comments, None);
    analysis
        .blocks
        .into_iter()
        .filter(|b| b.end_line > b.start_line)
        .map(|b| FoldRange { start_line: b.start_line, end_line: b.end_line, kind: "region".into() })
        .collect()
}

/// Document highlights for matching Stitcher identifiers across comments in the same file.
pub fn document_highlights(doc: &Document, at: Position) -> Vec<Highlight> {
    let Some(offset) = text::offset(&doc.text, at) else {
        return Vec::new();
    };
    let comments = stitcher::scan_document(&doc.text, &doc.language);
    let Some(comment) = comments.iter().find(|c| c.full_span.contains(offset)) else {
        return Vec::new();
    };
    let Some(tok) = comment
        .tokens
        .iter()
        .find(|t| t.kind == TokenKind::Identifier && t.span.contains(offset))
    else {
        return Vec::new();
    };
    let target = &tok.text;

    comments
        .iter()
        .flat_map(|c| c.tokens.iter())
        .filter(|t| t.kind == TokenKind::Identifier && &t.text == target)
        .map(|t| Highlight { range: span_to_range(&doc.text, t.span), kind: "read".into() })
        .collect()
}

/// Gutter actions on inactive Stitcher branches to quickly switch to a matching version.
pub fn gutter_actions(doc: &Document, sc: Option<&StonecutterProject>) -> Vec<GutterAction> {
    let Some(project) = sc else {
        return Vec::new();
    };
    let comments = stitcher::scan_document(&doc.text, &doc.language);
    if comments.is_empty() {
        return Vec::new();
    }
    let analysis = stitcher::analyze_document(&comments, Some(project));
    let mut out = Vec::new();

    for cov in &analysis.coverage {
        if cov.active_taken == Some(false)
            && let Some(first_ver) = cov.taken.first()
        {
            let comment = &comments[cov.comment_index];
            out.push(GutterAction {
                line: comment.line,
                icon: Some("icons/stonecutter.svg".into()),
                tooltip: format!("Switch Stonecutter active version to {first_ver}"),
                command: "switch-to".into(),
                argument: Some(first_ver.clone()),
            });
        }
    }

    out
}

/// Prepare rename for Stitcher identifiers (constants, swaps, replacements, targets).
pub fn prepare_rename(doc: &Document, at: Position) -> Option<PrepareRename> {
    let offset = text::offset(&doc.text, at)?;
    let comments = stitcher::scan_document(&doc.text, &doc.language);
    let comment = comments.iter().find(|c| c.full_span.contains(offset))?;
    let tok = comment
        .tokens
        .iter()
        .find(|t| t.kind == TokenKind::Identifier && t.span.contains(offset))?;
    Some(PrepareRename {
        range: span_to_range(&doc.text, tok.span),
        placeholder: Some(tok.text.clone()),
    })
}

/// Renames all occurrences of a Stitcher identifier in the current document.
pub fn rename(doc: &Document, at: Position, new_name: &str) -> Result<Vec<(String, Vec<TextEdit>)>, openidea_plugin::Error> {
    if !is_valid_identifier(new_name) {
        return Err(openidea_plugin::Error::Invalid(format!(
            "`{new_name}` is not a valid Stitcher identifier"
        )));
    }
    let Some(offset) = text::offset(&doc.text, at) else {
        return Ok(Vec::new());
    };
    let comments = stitcher::scan_document(&doc.text, &doc.language);
    let Some(comment) = comments.iter().find(|c| c.full_span.contains(offset)) else {
        return Ok(Vec::new());
    };
    let Some(tok) = comment
        .tokens
        .iter()
        .find(|t| t.kind == TokenKind::Identifier && t.span.contains(offset))
    else {
        return Ok(Vec::new());
    };
    let old_name = &tok.text;

    let edits: Vec<TextEdit> = comments
        .iter()
        .flat_map(|c| c.tokens.iter())
        .filter(|t| t.kind == TokenKind::Identifier && &t.text == old_name)
        .map(|t| TextEdit { range: span_to_range(&doc.text, t.span), text: new_name.to_string() })
        .collect();

    if edits.is_empty() {
        Ok(Vec::new())
    } else {
        Ok(vec![(doc.path.clone(), edits)])
    }
}

pub fn is_controller_file(path: &str) -> bool {
    let lower = path.replace('\\', "/").to_ascii_lowercase();
    lower.ends_with("/stonecutter.gradle.kts")
        || lower.ends_with("/stonecutter.gradle")
        || lower == "stonecutter.gradle.kts"
        || lower == "stonecutter.gradle"
}
