//! IDE0063 (`csharp_prefer_simple_using_statement`): `using (var x = e) { ... }` becomes
//! `using var x = e;` followed by the block's statements.
//!
//! The analyzer is Roslyn's `UseSimpleUsingStatementDiagnosticAnalyzer` (C# 8 and later):
//!
//! - the using statement is a statement of a block or of the compilation unit (top-level
//!   statements), not of a switch section or an embedded statement;
//! - it and every using statement directly nested in it (`using (a) using (b) { }`) declare
//!   variables;
//! - it is the last statement of the block once local functions are skipped, or it is
//!   followed by `break`, `continue`, `return;` or `return <constant>;`;
//! - no statement before it, nor any statement of the innermost body, is a `goto` or a
//!   labeled statement;
//! - the variables it declares, and the locals of the innermost block, do not collide with
//!   another symbol of the same name declared anywhere in the block's statements.
//!
//! The fix (`UseSimpleUsingStatementCodeFixProvider`) replaces the statement with the using
//! declarations and the innermost body's statements, keeping their trivia (comments of the
//! braces are moved onto the statements), and annotates them all with
//! `Formatter.Annotation`: the code-fix cleanup formats them in full, from the token before
//! the first one to the token after the last one.

use std::collections::HashSet;

use csfmt_config::FormatOptions;
use csfmt_syntax::{SyntaxElement, SyntaxKind, SyntaxNode, SyntaxToken, SyntaxTrivia};

use crate::parse_source;

/// Applies IDE0063 to `source`. Returns the new text and the byte ranges of the new text
/// that the fix annotates with `Formatter.Annotation` (each extended to the first token
/// after the last statement, whose leading gap the formatter formats too).
pub(crate) fn apply_simple_using_statement(
    source: &str,
    options: &FormatOptions,
) -> (String, Vec<(usize, usize)>) {
    if options.prefer_simple_using_statement != Some(true)
        || options.is_rule_disabled("IDE0063", Some("csharp_prefer_simple_using_statement"))
        || !options.language_at_least(80)
    {
        return (source.to_string(), Vec::new());
    }
    let parse = parse_source(source, options);
    if !parse.errors().is_empty() {
        return (source.to_string(), Vec::new());
    }
    let root = parse.syntax();
    let file = FileFacts::collect(root);
    let mut reported = Vec::new();
    find_reportable(root, root, &file, &mut reported);
    if reported.is_empty() {
        return (source.to_string(), Vec::new());
    }
    reported.sort_by_key(|n| n.range().start);
    let ctx = Ctx { src: source, reported };
    let mut out = String::with_capacity(source.len());
    let mut ranges = Vec::new();
    ctx.render(0, source.len(), &mut out, Some(&mut ranges));
    // Extend each range to the token after it: `Formatter.Annotation` formats from the
    // token before the first annotated token to the token after the last one.
    let new_parse = parse_source(&out, options);
    let starts: Vec<usize> = new_parse
        .syntax()
        .tokens()
        .filter(|t| t.kind != SyntaxKind::Eof && t.range.start < t.range.end)
        .map(|t| t.range.start)
        .collect();
    for range in &mut ranges {
        let next = starts.partition_point(|&s| s < range.1);
        range.1 = starts.get(next).map_or(out.len() + 1, |&s| s + 1);
    }
    (out, ranges)
}

/// Facts about the whole file the analyzer's semantic checks need: names of constants and
/// enums declared in it (for `return <constant>;`).
struct FileFacts {
    const_names: HashSet<String>,
    enum_names: HashSet<String>,
}

impl FileFacts {
    fn collect(root: &SyntaxNode) -> Self {
        let mut facts = FileFacts { const_names: HashSet::new(), enum_names: HashSet::new() };
        for node in std::iter::once(root).chain(root.descendants()) {
            match node.kind() {
                SyntaxKind::FieldDeclaration | SyntaxKind::LocalDeclarationStatement => {
                    let ch = node.children();
                    if ch.iter().any(|c| c.as_token().is_some_and(|t| t.is_keyword("const"))) {
                        for name in declarator_names(ch) {
                            facts.const_names.insert(name.text.clone());
                        }
                    }
                }
                SyntaxKind::EnumDeclaration => {
                    if let Some(name) = node
                        .child_tokens()
                        .skip_while(|t| !t.is_keyword("enum"))
                        .nth(1)
                    {
                        facts.enum_names.insert(name.text.clone());
                    }
                }
                _ => {}
            }
        }
        facts
    }
}

/// The parts of a `using (...) statement` (not a `using` declaration).
struct UsingParts<'a> {
    open: usize,
    close: usize,
    body: &'a SyntaxNode,
}

fn using_parts(node: &SyntaxNode) -> Option<UsingParts<'_>> {
    if node.kind() != SyntaxKind::UsingStatement {
        return None;
    }
    let ch = node.children();
    let open = ch.iter().position(|c| c.kind() == SyntaxKind::OpenParen)?;
    // The body is the last child; the `)` is right before it.
    let body = ch.last()?.as_node()?;
    let close = ch.len() - 2;
    if close <= open || ch[close].kind() != SyntaxKind::CloseParen {
        return None;
    }
    Some(UsingParts { open, close, body })
}

/// The using statement declares variables (`UsingStatementSyntax.Declaration != null`): its
/// parentheses hold a type and declarators, not a single expression.
fn declares_variables(node: &SyntaxNode, parts: &UsingParts<'_>) -> bool {
    let inner = &node.children()[parts.open + 1..parts.close];
    inner.len() >= 2
}

/// The statements of a block, or the top-level statements of a compilation unit.
fn block_statements(block: &SyntaxNode) -> Vec<&SyntaxNode> {
    block.child_nodes().filter(|n| n.kind().is_statement()).collect()
}

fn find_reportable<'a>(
    root: &SyntaxNode,
    node: &'a SyntaxNode,
    file: &FileFacts,
    out: &mut Vec<&'a SyntaxNode>,
) {
    let block_like = matches!(node.kind(), SyntaxKind::Block | SyntaxKind::CompilationUnit);
    for child in node.child_nodes() {
        if block_like
            && is_reportable(node, child, file)
            && !is_suppressed(root, child)
        {
            out.push(child);
        }
        find_reportable(root, child, file, out);
    }
}

/// The diagnostic is reported on the `using` keyword: a `#pragma warning disable IDE0063`
/// or a `[SuppressMessage]` there suppresses it.
fn is_suppressed(root: &SyntaxNode, using: &SyntaxNode) -> bool {
    let offset = using
        .child_tokens()
        .find(|t| t.is_keyword("using"))
        .map_or(using.range().start, |t| t.range.start);
    crate::suppression::is_diagnostic_suppressed(root, offset, "IDE0063")
}

fn is_reportable(parent: &SyntaxNode, using: &SyntaxNode, file: &FileFacts) -> bool {
    let Some(parts) = using_parts(using) else {
        return false;
    };
    // Every directly nested using statement must declare variables too.
    let mut chain = vec![using];
    let mut current = (using, parts);
    loop {
        if !declares_variables(current.0, &current.1) {
            return false;
        }
        let body = current.1.body;
        match using_parts(body) {
            Some(inner) => {
                chain.push(body);
                current = (body, inner);
            }
            None => break,
        }
    }
    let innermost_body = current.1.body;
    let statements = block_statements(parent);
    let Some(index) = statements.iter().position(|s| std::ptr::eq(*s, using)) else {
        return false;
    };
    if !value_does_not_leak(&statements, index, file) {
        return false;
    }
    // No `goto` / label before the using or in the innermost body.
    let inner_statements = if innermost_body.kind() == SyntaxKind::Block {
        block_statements(innermost_body)
    } else {
        vec![innermost_body]
    };
    if statements[..index].iter().chain(inner_statements.iter()).any(|s| is_goto_or_labeled(s)) {
        return false;
    }
    !causes_variable_collision(&statements, &chain, innermost_body)
}

/// `IsGotoOrLabeledStatement`: `SyntaxKind.GotoStatement` is `goto label;` only (not
/// `goto case` / `goto default`).
fn is_goto_or_labeled(statement: &SyntaxNode) -> bool {
    match statement.kind() {
        SyntaxKind::LabeledStatement => true,
        SyntaxKind::GotoStatement => !statement
            .child_tokens()
            .nth(1)
            .is_some_and(|t| t.is_keyword("case") || t.is_keyword("default")),
        _ => false,
    }
}

/// `UsingValueDoesNotLeakToFollowingStatements`.
fn value_does_not_leak(statements: &[&SyntaxNode], mut index: usize, file: &FileFacts) -> bool {
    while index + 1 < statements.len() && statements[index + 1].kind() == SyntaxKind::LocalFunctionStatement {
        index += 1;
    }
    let Some(next) = statements.get(index + 1) else {
        return true;
    };
    match next.kind() {
        SyntaxKind::BreakStatement | SyntaxKind::ContinueStatement => true,
        SyntaxKind::ReturnStatement => {
            let ch = next.children();
            // `return` `;` or `return` <expr> `;`
            match ch.len() {
                2 => true,
                3 => is_constant(&ch[1], file),
                _ => false,
            }
        }
        _ => false,
    }
}

/// `SemanticModel.GetConstantValue(expr).HasValue`, for what the file shows: literals,
/// `default`, `nameof`, operators and predefined-type casts over constants, constants and
/// enum members declared in the file, and the constants of the predefined numeric types.
/// Anything else (a constant declared in another file) counts as not constant: csfmt then
/// leaves the using statement.
fn is_constant(elem: &SyntaxElement, file: &FileFacts) -> bool {
    match elem {
        SyntaxElement::Token(t) => match t.kind {
            SyntaxKind::NumericLiteral | SyntaxKind::CharLiteral => true,
            SyntaxKind::StringLiteral => !t.text.starts_with('$') && !t.text.starts_with("@$")
                || !has_interpolation_hole(&t.text),
            SyntaxKind::Keyword => matches!(t.text.as_str(), "true" | "false" | "null" | "default"),
            SyntaxKind::Identifier | SyntaxKind::ContextualKeyword => file.const_names.contains(&t.text),
            _ => false,
        },
        SyntaxElement::Node(n) => {
            let ch = n.children();
            match n.kind() {
                SyntaxKind::ParenthesizedExpression => ch.len() == 3 && is_constant(&ch[1], file),
                SyntaxKind::PrefixUnaryExpression => {
                    ch.len() == 2
                        && ch[0].as_token().is_some_and(|t| matches!(t.text.as_str(), "-" | "+" | "~" | "!"))
                        && is_constant(&ch[1], file)
                }
                SyntaxKind::BinaryExpression => {
                    ch.len() == 3
                        && ch[1].as_token().is_some_and(|t| {
                            !matches!(t.text.as_str(), "is" | "as" | "??")
                        })
                        && is_constant(&ch[0], file)
                        && is_constant(&ch[2], file)
                }
                SyntaxKind::ConditionalExpression => ch
                    .iter()
                    .filter(|c| !c.as_token().is_some_and(|t| t.text == "?" || t.text == ":"))
                    .all(|c| is_constant(c, file)),
                SyntaxKind::CastExpression => {
                    ch.len() == 4
                        && ch[1].as_token().is_some_and(|t| {
                            t.kind == SyntaxKind::Keyword
                                && is_predefined_type(&t.text)
                                && t.text != "object"
                        })
                        && is_constant(&ch[3], file)
                }
                SyntaxKind::DefaultExpression => match ch.len() {
                    1 => true,
                    4 => ch[2]
                        .as_token()
                        .is_some_and(|t| t.kind == SyntaxKind::Keyword && is_predefined_type(&t.text)),
                    _ => false,
                },
                SyntaxKind::NameOfExpression => true,
                SyntaxKind::InvocationExpression => {
                    ch.first().and_then(SyntaxElement::as_token).is_some_and(|t| t.text == "nameof")
                }
                SyntaxKind::MemberAccessExpression => {
                    if ch.len() != 3 || ch[1].kind() != SyntaxKind::Dot {
                        return false;
                    }
                    let (Some(left), Some(right)) = (ch[0].as_token(), ch[2].as_token()) else {
                        return false;
                    };
                    if left.kind == SyntaxKind::Keyword {
                        return predefined_constant(&left.text, &right.text);
                    }
                    file.enum_names.contains(&left.text) || file.const_names.contains(&right.text)
                }
                _ => false,
            }
        }
    }
}

/// An interpolated string with a `{` hole (not `{{`).
fn has_interpolation_hole(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if bytes.get(i + 1) == Some(&b'{') {
                i += 2;
                continue;
            }
            return true;
        }
        i += 1;
    }
    false
}

/// `int.MaxValue` and the other `const` members of the predefined types.
fn predefined_constant(ty: &str, member: &str) -> bool {
    match ty {
        "byte" | "sbyte" | "short" | "ushort" | "int" | "uint" | "long" | "ulong" | "char" => {
            matches!(member, "MaxValue" | "MinValue")
        }
        "float" | "double" => matches!(
            member,
            "MaxValue" | "MinValue" | "Epsilon" | "NaN" | "PositiveInfinity" | "NegativeInfinity"
        ),
        "decimal" => matches!(member, "MaxValue" | "MinValue" | "One" | "Zero" | "MinusOne"),
        _ => false,
    }
}

fn is_predefined_type(text: &str) -> bool {
    matches!(
        text,
        "bool" | "byte" | "sbyte" | "short" | "ushort" | "int" | "uint" | "long" | "ulong"
            | "float" | "double" | "decimal" | "char" | "string" | "object"
    )
}

// -----------------------------------------------------------------------------
// Variable collisions (`CausesVariableCollision`)
// -----------------------------------------------------------------------------

/// The using's variables (and the innermost block's own locals) would move into the
/// parent block's scope: they must not share their name with another symbol declared in
/// the parent block's statements (`SemanticModel.GetAllDeclaredSymbols`).
fn causes_variable_collision(statements: &[&SyntaxNode], chain: &[&SyntaxNode], innermost_body: &SyntaxNode) -> bool {
    let mut locals: Vec<(String, usize)> = Vec::new();
    for using in chain {
        if let Some(parts) = using_parts(using) {
            let inner = &using.children()[parts.open + 1..parts.close];
            for name in declarator_names(inner) {
                locals.push((name.text.clone(), name.range.start));
            }
            for elem in inner {
                if let Some(n) = elem.as_node() {
                    expression_variables(n, &mut locals);
                }
            }
        }
    }
    if innermost_body.kind() == SyntaxKind::Block {
        for statement in block_statements(innermost_body) {
            block_scope_locals(statement, &mut locals);
        }
    } else {
        // An embedded statement's expression variables (`Goo(out var x);`) move too.
        block_scope_locals(innermost_body, &mut locals);
    }
    if locals.is_empty() {
        return false;
    }
    let mut existing: Vec<(String, usize)> = Vec::new();
    for statement in statements {
        declared_symbols(statement, &mut existing);
    }
    let own: HashSet<usize> = locals.iter().map(|l| l.1).collect();
    let names: HashSet<&str> = locals.iter().map(|l| l.0.as_str()).collect();
    existing
        .iter()
        .any(|(name, pos)| names.contains(name.as_str()) && !own.contains(pos))
}

/// The locals a statement declares in its enclosing block's scope (Roslyn's
/// `LocalScopeBinder.BuildLocals`): the declarators of a local declaration (and of a `using`
/// declaration), and the expression variables (`out var`, pattern designations) of an
/// expression statement, a local declaration, the condition of an `if`, `return`, `throw`,
/// `yield return`, `goto case`, and the expressions of `switch` and `lock`.
fn block_scope_locals(statement: &SyntaxNode, out: &mut Vec<(String, usize)>) {
    let mut statement = statement;
    while statement.kind() == SyntaxKind::LabeledStatement {
        match statement.child_nodes().find(|n| n.kind().is_statement()) {
            Some(inner) => statement = inner,
            None => return,
        }
    }
    let ch = statement.children();
    match statement.kind() {
        SyntaxKind::LocalDeclarationStatement => {
            for name in declarator_names(ch) {
                out.push((name.text.clone(), name.range.start));
            }
            for n in statement.child_nodes() {
                expression_variables(n, out);
            }
        }
        SyntaxKind::UsingStatement if using_parts(statement).is_none() => {
            for name in declarator_names(ch) {
                out.push((name.text.clone(), name.range.start));
            }
            for n in statement.child_nodes() {
                expression_variables(n, out);
            }
        }
        SyntaxKind::ExpressionStatement
        | SyntaxKind::ReturnStatement
        | SyntaxKind::ThrowStatement
        | SyntaxKind::YieldStatement
        | SyntaxKind::GotoStatement => {
            for n in statement.child_nodes() {
                expression_variables(n, out);
            }
        }
        SyntaxKind::IfStatement | SyntaxKind::SwitchStatement | SyntaxKind::LockStatement => {
            // The parenthesized expression only.
            let open = ch.iter().position(|c| c.kind() == SyntaxKind::OpenParen);
            let close = ch.iter().position(|c| c.kind() == SyntaxKind::CloseParen);
            if let (Some(o), Some(c)) = (open, close) {
                for elem in &ch[o + 1..c] {
                    if let Some(n) = elem.as_node() {
                        expression_variables(n, out);
                    }
                }
            }
        }
        _ => {}
    }
}

/// The variables an expression declares (`out var x`, `is T x`, deconstruction), not
/// looking into lambdas, which have their own scope.
fn expression_variables(node: &SyntaxNode, out: &mut Vec<(String, usize)>) {
    if node.kind() == SyntaxKind::LambdaExpression {
        return;
    }
    designations(node, out);
    for child in node.child_nodes() {
        expression_variables(child, out);
    }
}

/// Every symbol declared in `node`'s subtree, as `GetAllDeclaredSymbols` finds them: locals,
/// designations, `foreach` and `catch` variables, lambda and local function parameters,
/// local functions and their type parameters, labels and query range variables (not
/// anonymous type members or tuple element names).
fn declared_symbols(node: &SyntaxNode, out: &mut Vec<(String, usize)>) {
    let mut found = Vec::new();
    collect_declared(node, &mut found);
    let mut seen = HashSet::new();
    for (name, pos) in found {
        if seen.insert(pos) {
            out.push((name, pos));
        }
    }
}

fn push_name(tok: &SyntaxToken, out: &mut Vec<(String, usize)>) {
    if can_be_name(tok) && tok.text != "_" {
        out.push((tok.text.clone(), tok.range.start));
    }
}

fn collect_declared(node: &SyntaxNode, out: &mut Vec<(String, usize)>) {
    let ch = node.children();
    match node.kind() {
        SyntaxKind::LocalDeclarationStatement | SyntaxKind::FieldDeclaration => {
            for name in declarator_names(ch) {
                push_name(name, out);
            }
        }
        SyntaxKind::UsingStatement | SyntaxKind::ForStatement | SyntaxKind::FixedStatement => {
            match using_parts(node).filter(|_| node.kind() == SyntaxKind::UsingStatement) {
                Some(parts) => {
                    if declares_variables(node, &parts) {
                        for name in declarator_names(&ch[parts.open + 1..parts.close]) {
                            push_name(name, out);
                        }
                    }
                }
                None => {
                    let start = ch.iter().position(|c| c.kind() == SyntaxKind::OpenParen).map_or(0, |p| p + 1);
                    let end = ch[start..]
                        .iter()
                        .position(|c| matches!(c.kind(), SyntaxKind::Semicolon | SyntaxKind::CloseParen))
                        .map_or(ch.len(), |p| start + p);
                    let header = &ch[start..end];
                    if (header.len() >= 2 && header[1].as_token().is_some_and(can_be_name))
                        || node.kind() == SyntaxKind::UsingStatement
                    {
                        for name in declarator_names(header) {
                            push_name(name, out);
                        }
                    }
                }
            }
        }
        SyntaxKind::ForEachStatement => {
            if let Some(in_pos) = ch.iter().position(|c| c.as_token().is_some_and(|t| t.is_keyword("in")))
                && let Some(t) = ch[in_pos - 1].as_token()
            {
                push_name(t, out);
            }
        }
        SyntaxKind::LambdaExpression if !ch.iter().any(|c| c.kind() == SyntaxKind::ParameterList) => {
            for c in ch {
                match c.as_token() {
                    Some(t) if t.text == "=>" => break,
                    Some(t) if !t.is_keyword("async") && !t.is_keyword("static") => push_name(t, out),
                    _ => {}
                }
            }
        }
        SyntaxKind::Parameter => {
            let end = ch.iter().position(|c| c.as_token().is_some_and(|t| t.text == "=")).unwrap_or(ch.len());
            if end > 0
                && let Some(t) = ch[end - 1].as_token()
            {
                push_name(t, out);
            }
        }
        SyntaxKind::LocalFunctionStatement => {
            if let Some(p) = ch
                .iter()
                .position(|c| matches!(c.kind(), SyntaxKind::TypeParameterList | SyntaxKind::ParameterList))
                && p > 0
                && let Some(t) = ch[p - 1].as_token()
            {
                push_name(t, out);
            }
        }
        SyntaxKind::TypeParameterList => {
            for t in node.child_tokens() {
                push_name(t, out);
            }
        }
        SyntaxKind::LabeledStatement => {
            if let Some(t) = ch.first().and_then(SyntaxElement::as_token) {
                push_name(t, out);
            }
        }
        SyntaxKind::QueryClause => {
            for (i, c) in ch.iter().enumerate() {
                let Some(t) = c.as_token() else { continue };
                if t.is_keyword("in") && i > 0 {
                    if let Some(name) = ch[i - 1].as_token() {
                        push_name(name, out);
                    }
                } else if (t.is_keyword("let") || t.is_keyword("into"))
                    && let Some(name) = ch.get(i + 1).and_then(SyntaxElement::as_token)
                {
                    push_name(name, out);
                }
            }
        }
        _ => {}
    }
    designations(node, out);
    for child in node.child_nodes() {
        collect_declared(child, out);
    }
}

/// Designations among `node`'s direct children: a name right after a type (`is int i`,
/// `out var x`, `case Foo f:`, `(int a, var b) = t`), after a property, positional or list
/// pattern (`is { } x`), and the names of a `var (a, b)` deconstruction.
fn designations(node: &SyntaxNode, out: &mut Vec<(String, usize)>) {
    let ch = node.children();
    if node.kind() == SyntaxKind::TupleExpression
        && ch.first().and_then(SyntaxElement::as_token).is_some_and(|t| t.text == "var")
    {
        for t in node.tokens() {
            if t.text != "var" {
                push_name(t, out);
            }
        }
        return;
    }
    let pattern_context = matches!(
        node.kind(),
        SyntaxKind::BinaryExpression | SyntaxKind::SwitchLabel | SyntaxKind::SwitchExpressionArm
    );
    for i in 1..ch.len() {
        let Some(t) = ch[i].as_token() else { continue };
        if !can_be_name(t) || t.text == "_" {
            continue;
        }
        if ch.get(i + 1).and_then(SyntaxElement::as_token).is_some_and(|n| {
            matches!(n.text.as_str(), "." | "(" | "<" | "::" | "[")
        }) {
            continue;
        }
        let ends_type = match &ch[i - 1] {
            SyntaxElement::Node(n) => matches!(
                n.kind(),
                SyntaxKind::GenericName
                    | SyntaxKind::QualifiedName
                    | SyntaxKind::ArrayType
                    | SyntaxKind::NullableType
                    | SyntaxKind::TupleType
            ),
            SyntaxElement::Token(p) => match p.kind {
                SyntaxKind::Identifier => true,
                SyntaxKind::Keyword => is_predefined_type(&p.text) || p.text == "void",
                SyntaxKind::ContextualKeyword => matches!(p.text.as_str(), "var" | "dynamic" | "nint" | "nuint"),
                SyntaxKind::CloseBrace | SyntaxKind::CloseParen | SyntaxKind::CloseBracket => pattern_context,
                _ => false,
            },
        };
        if ends_type {
            push_name(t, out);
        }
    }
}

/// A token that can name a symbol: an identifier, or a contextual keyword that is not
/// syntax where a name can stand.
fn can_be_name(tok: &SyntaxToken) -> bool {
    match tok.kind {
        SyntaxKind::Identifier => true,
        SyntaxKind::ContextualKeyword => !matches!(
            tok.text.as_str(),
            "and" | "or" | "not" | "when" | "with" | "into" | "on" | "equals" | "by" | "ascending"
                | "descending" | "select" | "where" | "orderby" | "group" | "let" | "join" | "from"
                | "async" | "await" | "var" | "dynamic" | "nameof" | "unmanaged" | "notnull"
                | "global" | "alias" | "allows" | "nint" | "nuint" | "scoped"
        ),
        _ => false,
    }
}

/// The declarator names of a flat declaration: `[modifiers] Type a [= e], b [= e] ...`.
fn declarator_names(children: &[SyntaxElement]) -> Vec<&SyntaxToken> {
    let mut names = Vec::new();
    let mut seen_type = false;
    let mut expect_name = false;
    for child in children {
        match child {
            SyntaxElement::Token(t)
                if !seen_type
                    && (t.kind.is_keyword() || t.kind == SyntaxKind::ContextualKeyword)
                    && matches!(
                        t.text.as_str(),
                        "const" | "ref" | "readonly" | "scoped" | "using" | "await" | "static"
                            | "unsafe" | "volatile" | "public" | "private" | "protected" | "internal"
                            | "new" | "fixed" | "required" | "file"
                    ) =>
            {
                continue;
            }
            SyntaxElement::Token(t) if t.kind == SyntaxKind::OpenParen && !seen_type => continue,
            _ if !seen_type => {
                seen_type = true;
                expect_name = true;
            }
            SyntaxElement::Token(t) if expect_name && can_be_name(t) => {
                names.push(t);
                expect_name = false;
            }
            SyntaxElement::Token(t) if t.kind == SyntaxKind::Comma => expect_name = true,
            SyntaxElement::Token(t) if matches!(t.kind, SyntaxKind::Semicolon | SyntaxKind::CloseParen) => break,
            _ => expect_name = false,
        }
    }
    names
}

// -----------------------------------------------------------------------------
// The fix
// -----------------------------------------------------------------------------

struct Ctx<'a> {
    src: &'a str,
    /// The reported using statements, by position.
    reported: Vec<&'a SyntaxNode>,
}

impl Ctx<'_> {
    /// Copies `src[start..end]`, expanding the reported using statements in it. `ranges`
    /// collects the output range of each outermost expansion's statements.
    fn render(&self, start: usize, end: usize, out: &mut String, mut ranges: Option<&mut Vec<(usize, usize)>>) {
        let mut pos = start;
        for u in &self.reported {
            let r = u.range();
            if r.start < pos || r.end > end {
                continue;
            }
            out.push_str(&self.src[pos..r.start]);
            let first = u.first_token().map_or(r.start, |t| t.range.start);
            let begin = out.len() + (first - r.start);
            self.expand(u, out);
            if let Some(ranges) = ranges.as_deref_mut() {
                ranges.push((begin, out.len()));
            }
            pos = r.end;
        }
        out.push_str(&self.src[pos..end]);
    }

    /// `Expand(UsingStatementSyntax)`: the statements replacing `using`, then the trivia
    /// before the innermost block's `}` when it holds comments or directives.
    fn expand(&self, using: &SyntaxNode, out: &mut String) {
        if let Some(remaining) = self.expand_into(using, out)
            && remaining.iter().any(|t| is_comment(t) || t.kind == SyntaxKind::PreprocessorDirective)
        {
            elastic_newline(out);
            out.push_str(&trivia_text(self.src, remaining));
        }
    }

    fn expand_into<'n>(&self, using: &'n SyntaxNode, out: &mut String) -> Option<&'n [SyntaxTrivia]> {
        let parts = using_parts(using).expect("reported using statements have parentheses");
        let ch = using.children();
        let src = self.src;
        let open = ch[parts.open].as_token().expect("token");
        let close = ch[parts.close].as_token().expect("token");
        // `[await] using` with its trivia (the elastic marker after `using` is formatted).
        out.push_str(&src[using.range().start..open.full_range().start]);
        // `using(var x = ...)`: the formatter separates the keyword from the declaration.
        if !out.ends_with(char::is_whitespace) {
            out.push(' ');
        }
        // The declaration, without the parentheses and their trivia.
        let decl_start = ch[parts.open + 1].range().start;
        let decl_end = ch[parts.close - 1].range().end;
        out.push_str(&src[decl_start..decl_end]);
        out.push(';');
        out.push_str(&trivia_text(src, &close.trailing_trivia));
        let close_has_eol = close.has_trailing_newline();
        let body = parts.body;
        match body.kind() {
            SyntaxKind::Block => {
                let statements = block_statements(body);
                let open_brace = body.first_token().expect("block has `{`");
                let close_brace = body.last_token().expect("block has `}`");
                let (Some(first), Some(last)) = (statements.first(), statements.last()) else {
                    return Some(&close_brace.leading_trivia);
                };
                // Prepended to the first statement, in this order.
                let brace_leading = open_brace
                    .leading_trivia
                    .iter()
                    .any(|t| is_comment(t) || t.kind == SyntaxKind::PreprocessorDirective);
                if brace_leading {
                    out.push_str(&trivia_text(src, &open_brace.leading_trivia));
                }
                let brace_trailing = open_brace.trailing_trivia.iter().any(is_comment);
                if brace_trailing {
                    out.push_str(&trivia_text(src, &open_brace.trailing_trivia));
                }
                if !close_has_eol {
                    elastic_newline(out);
                }
                // With the elastic line break and nothing but whitespace in the gap, the
                // formatter writes the rule's single line break: blank lines go.
                let first_leading = first.first_token().map_or(&[][..], |t| &t.leading_trivia[..]);
                let collapse = !close_has_eol
                    && !brace_leading
                    && !brace_trailing
                    && first_leading
                        .iter()
                        .all(|t| matches!(t.kind, SyntaxKind::Whitespace | SyntaxKind::EndOfLine));
                let at = out.len();
                self.render(first.range().start, last.range().end, out, None);
                if collapse {
                    let blank = out[at..].len() - out[at..].trim_start_matches([' ', '\t', '\r', '\n']).len();
                    let indent = out[at..at + blank].rfind(['\r', '\n']).map_or(0, |p| p + 1);
                    out.replace_range(at..at + indent, "");
                }
                if close_brace.trailing_trivia.iter().any(is_comment) {
                    out.push_str(&trivia_text(src, &close_brace.trailing_trivia));
                }
                Some(&close_brace.leading_trivia)
            }
            SyntaxKind::UsingStatement if using_parts(body).is_some() => self.expand_into(body, out),
            _ => {
                self.render(body.range().start, body.range().end, out, None);
                None
            }
        }
    }
}

fn is_comment(t: &SyntaxTrivia) -> bool {
    matches!(t.kind, SyntaxKind::SingleLineComment | SyntaxKind::MultiLineComment)
}

fn trivia_text(src: &str, trivia: &[SyntaxTrivia]) -> String {
    match (trivia.first(), trivia.last()) {
        (Some(first), Some(last)) => src[first.range.start..last.range.end].to_string(),
        _ => String::new(),
    }
}

/// An elastic line break (`ElasticCarriageReturnLineFeed`): the formatter puts the next
/// token on its own line, but does not add a blank line where a line break already is.
fn elastic_newline(out: &mut String) {
    let trimmed = out.trim_end_matches([' ', '\t']);
    if !trimmed.ends_with(['\n', '\r']) {
        out.push('\n');
    }
}
