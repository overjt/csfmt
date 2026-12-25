//! `dotnet format style` for the expression-bodied member rules: IDE0021 (constructors),
//! IDE0022 (methods), IDE0023 (conversion operators), IDE0024 (operators), IDE0025
//! (properties), IDE0026 (indexers), IDE0027 (accessors) and IDE0061 (local functions).
//!
//! Mirrors Roslyn's `UseExpressionBodyDiagnosticAnalyzer` and `UseExpressionBodyCodeFixProvider`
//! (`UseExpressionBodyHelper<T>`, `BlockSyntaxExtensions.TryConvertToExpressionBody`,
//! `ArrowExpressionClauseSyntaxExtensions.TryConvertToBlock`). `dotnet format` fixes one
//! diagnostic id at a time (a fix-all over the document, then the code-action cleanup), so
//! each id is one pass over the current text, in id order.
//!
//! IDE0053 (lambdas, `UseExpressionBodyForLambda*`) is applied where syntax decides it: a
//! block of one `return expr;` or `throw expr;` becomes an expression body, and `=> throw
//! expr` becomes a block. The other conversions need the semantic model: a block of one
//! expression statement may change overload resolution (`SpeculationAnalyzer`), and an
//! expression body becomes `return expr;` or `expr;` by the delegate's return type, and is
//! not converted at all for an expression tree. Those are left, and IDE0053 stays among the
//! diagnostics csfmt names as not fixed (`--dotnet-fallback` hands them to dotnet).

use csfmt_config::{ExpressionBodyPreference, FormatOptions, IndentStyle, Severity};
use csfmt_syntax::{SyntaxKind, SyntaxNode, SyntaxToken, SyntaxTrivia};

use crate::changes::ChangeTracker;
use crate::code_style::{fallback_newline, format_fix_keeping, new_token};
use crate::parse_source;

/// The declarations one diagnostic id covers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Target {
    Constructor,
    Method,
    ConversionOperator,
    Operator,
    Property,
    Indexer,
    Accessor,
    Lambda,
    LocalFunction,
}

struct Pass {
    id: &'static str,
    option: &'static str,
    target: Target,
    description: &'static str,
}

const PASSES: &[Pass] = &[
    Pass {
        id: "IDE0021",
        option: "csharp_style_expression_bodied_constructors",
        target: Target::Constructor,
        description: "Use preferred body for constructors.",
    },
    Pass {
        id: "IDE0022",
        option: "csharp_style_expression_bodied_methods",
        target: Target::Method,
        description: "Use preferred body for methods.",
    },
    Pass {
        id: "IDE0023",
        option: "csharp_style_expression_bodied_operators",
        target: Target::ConversionOperator,
        description: "Use preferred body for conversion operators.",
    },
    Pass {
        id: "IDE0024",
        option: "csharp_style_expression_bodied_operators",
        target: Target::Operator,
        description: "Use preferred body for operators.",
    },
    Pass {
        id: "IDE0025",
        option: "csharp_style_expression_bodied_properties",
        target: Target::Property,
        description: "Use preferred body for properties.",
    },
    Pass {
        id: "IDE0026",
        option: "csharp_style_expression_bodied_indexers",
        target: Target::Indexer,
        description: "Use preferred body for indexers.",
    },
    Pass {
        id: "IDE0027",
        option: "csharp_style_expression_bodied_accessors",
        target: Target::Accessor,
        description: "Use preferred body for accessors.",
    },
    Pass {
        id: "IDE0053",
        option: "csharp_style_expression_bodied_lambdas",
        target: Target::Lambda,
        description: "Use preferred body for lambda expressions.",
    },
    Pass {
        id: "IDE0061",
        option: "csharp_style_expression_bodied_local_functions",
        target: Target::LocalFunction,
        description: "Use preferred body for local functions.",
    },
];

fn preference(options: &FormatOptions, target: Target) -> ExpressionBodyPreference {
    match target {
        Target::Constructor => options.expression_bodied_constructors,
        Target::Method => options.expression_bodied_methods,
        Target::ConversionOperator | Target::Operator => options.expression_bodied_operators,
        Target::Property => options.expression_bodied_properties,
        Target::Indexer => options.expression_bodied_indexers,
        Target::Accessor => options.expression_bodied_accessors,
        Target::Lambda => options.expression_bodied_lambdas,
        Target::LocalFunction => options.expression_bodied_local_functions,
    }
}

/// Runs the passes of every enabled id on `source` (options already resolved with
/// Roslyn's defaults) and records each pass's edits under its id.
pub(crate) fn apply_expression_body_rules(
    source: &str,
    options: &FormatOptions,
    mut tracker: Option<&mut ChangeTracker>,
) -> String {
    let mut current = source.to_string();
    // The tree of `current`, parsed again only after a pass changed it.
    let mut parse: Option<csfmt_syntax::Parse> = None;
    for pass in PASSES {
        if options.is_rule_disabled(pass.id, Some(pass.option)) {
            continue;
        }
        let pref = preference(options, pass.target);
        if pref == ExpressionBodyPreference::Preserve {
            continue;
        }
        let tree = parse.get_or_insert_with(|| parse_source(&current, options));
        if !tree.errors().is_empty() {
            return current;
        }
        let next = if pass.target == Target::Lambda {
            run_lambda_pass(&current, tree.syntax(), options, pref)
        } else {
            run_pass(&current, tree.syntax(), options, pass.target, pref)
        };
        let Some(next) = next else {
            continue;
        };
        if next != current {
            if let Some(t) = tracker.as_deref_mut() {
                t.record_rule(&current, &next, pass.id, pass.description);
            }
            current = next;
            parse = None;
        }
    }
    current
}

/// One replacement of the source: `[start, end)` becomes `text`.
struct Fix {
    start: usize,
    end: usize,
    text: String,
    /// Original offset where the formatted range ends (the start of the token after the
    /// declaration, formatted too: the fix's span is expanded to the next token).
    format_end: usize,
    /// Extra original ranges to format (the accessor list of a changed accessor).
    extra_format: Option<(usize, usize)>,
    /// Offsets in `text` (relative to its start) of tokens that keep the gap before them as
    /// written: the fix lays them out as the cleanup does.
    pinned: Vec<usize>,
    /// Original offsets of tokens that keep the gap before them.
    pinned_original: Vec<usize>,
    /// Offsets in `text` of pinned tokens whose gap the cleanup outdents with
    /// `indent_size = tab` (see [`expression_body_text`]).
    outdented: Vec<usize>,
}

fn run_pass(
    source: &str,
    root: &SyntaxNode,
    options: &FormatOptions,
    target: Target,
    pref: ExpressionBodyPreference,
) -> Option<String> {
    let cx = Cx::new(source, root, options);
    let mut fixes: Vec<Fix> = Vec::new();
    // Declarations converted to a block body in this pass, by the start of their last token
    // (for the continuation lines of the next declaration).
    let mut blocks: Vec<BlockInfo> = Vec::new();
    let generated = Generated::new(source, root);
    let mut parents: Vec<&SyntaxNode> = Vec::new();
    visit(root, &mut parents, &mut |node, parents| {
        if !matches_target(node, target) {
            return;
        }
        if generated.as_ref().is_some_and(|g| g.covers(node)) {
            return;
        }
        let fix = if target == Target::Accessor {
            // An accessor marked `[GeneratedCode]` is not reported either.
            let generated = |accessor: &SyntaxNode| {
                generated.as_ref().is_some_and(|g| g.marks(accessor))
            };
            accessor_list_fix(&cx, node, parents, pref, &generated)
        } else if pref == ExpressionBodyPreference::False || fixes_error(&cx, node, target) {
            to_block(&cx, node, parents, target, &mut blocks)
        } else {
            to_expression(&cx, node, parents, target, pref)
        };
        if let Some(fix) = fix
            && fixes.last().is_none_or(|f| f.end <= fix.start)
        {
            fixes.push(fix);
        }
    });
    if fixes.is_empty() {
        return Some(source.to_string());
    }

    // The text after the fixes, and the ranges the cleanup formats (in that text).
    let mut after = String::with_capacity(source.len() + 256);
    let mut pos = 0;
    let mut map: Vec<(usize, isize)> = Vec::new();
    let mut delta: isize = 0;
    for f in &fixes {
        after.push_str(&source[pos..f.start]);
        after.push_str(&f.text);
        pos = f.end;
        delta += f.text.len() as isize - (f.end - f.start) as isize;
        map.push((f.end, delta));
    }
    after.push_str(&source[pos..]);
    let to_after = |p: usize| -> usize {
        let d = map.iter().take_while(|&&(end, _)| end <= p).last().map_or(0, |&(_, d)| d);
        (p as isize + d) as usize
    };
    let mut ranges = Vec::new();
    let mut pinned = Vec::new();
    let mut outdented = Vec::new();
    for f in &fixes {
        let start = to_after(f.start);
        outdented.extend(f.outdented.iter().map(|&p| start + p));
        ranges.push((start, to_after(f.format_end)));
        if let Some((s, e)) = f.extra_format {
            ranges.push((to_after(s), to_after(e)));
        }
        pinned.extend(f.pinned.iter().map(|&p| start + p));
        pinned.extend(f.pinned_original.iter().map(|&p| to_after(p)));
    }
    Some(format_fix_keeping(&after, options, &ranges, &pinned, &[], &outdented))
}

/// The driver drops the diagnostics of declarations marked `[GeneratedCode]`. The index of
/// the tree that finds them is only built when the text names the attribute: a pass over a
/// large multi-target project builds it for every file, target and diagnostic id.
struct Generated<'a> {
    cst: crate::cst::CstIndex<'a>,
    ids: std::collections::HashMap<*const SyntaxNode, usize>,
}

impl<'a> Generated<'a> {
    fn new(source: &str, root: &'a SyntaxNode) -> Option<Self> {
        if !source.contains("GeneratedCode") {
            return None;
        }
        let cst = crate::cst::CstIndex::build(root);
        let ids = cst.nodes.iter().enumerate().map(|(i, n)| (std::ptr::from_ref(n.node), i)).collect();
        Some(Generated { cst, ids })
    }

    /// `node` is, or is inside, a declaration marked `[GeneratedCode]`.
    fn covers(&self, node: &SyntaxNode) -> bool {
        self.ids
            .get(&std::ptr::from_ref(node))
            .is_some_and(|&id| crate::style::in_generated_code_declaration(&self.cst, id))
    }

    /// `node` itself is marked `[GeneratedCode]`.
    fn marks(&self, node: &SyntaxNode) -> bool {
        self.ids
            .get(&std::ptr::from_ref(node))
            .is_some_and(|&id| crate::style::has_generated_code_attribute(&self.cst, id))
    }
}

fn visit<'a>(
    node: &'a SyntaxNode,
    parents: &mut Vec<&'a SyntaxNode>,
    f: &mut dyn FnMut(&'a SyntaxNode, &[&'a SyntaxNode]),
) {
    f(node, parents);
    parents.push(node);
    for child in node.child_nodes() {
        visit(child, parents, f);
    }
    parents.pop();
}

fn matches_target(node: &SyntaxNode, target: Target) -> bool {
    match (node.kind(), target) {
        (SyntaxKind::ConstructorDeclaration, Target::Constructor)
        | (SyntaxKind::MethodDeclaration, Target::Method)
        | (SyntaxKind::PropertyDeclaration, Target::Property)
        | (SyntaxKind::IndexerDeclaration, Target::Indexer)
        | (SyntaxKind::AccessorList, Target::Accessor)
        | (SyntaxKind::LocalFunctionStatement, Target::LocalFunction) => true,
        (SyntaxKind::OperatorDeclaration, Target::ConversionOperator) => is_conversion_operator(node),
        (SyntaxKind::OperatorDeclaration, Target::Operator) => !is_conversion_operator(node),
        _ => false,
    }
}

fn is_conversion_operator(node: &SyntaxNode) -> bool {
    node.child_tokens()
        .any(|t| t.kind == SyntaxKind::Keyword && (t.text == "implicit" || t.text == "explicit"))
}

/// The tokens of the document, to find the token before or after another.
struct Cx<'a> {
    src: &'a str,
    options: &'a FormatOptions,
    tokens: Vec<&'a SyntaxToken>,
    newline: &'static str,
}

impl<'a> Cx<'a> {
    fn new(src: &'a str, root: &'a SyntaxNode, options: &'a FormatOptions) -> Self {
        let tokens = root.tokens().collect();
        Cx { src, options, tokens, newline: fallback_newline(options) }
    }

    fn index_of(&self, token: &SyntaxToken) -> Option<usize> {
        let start = token.range.start;
        let i = self.tokens.partition_point(|t| t.range.start < start);
        (i..self.tokens.len())
            .take_while(|&j| self.tokens[j].range.start == start)
            .find(|&j| std::ptr::eq(self.tokens[j], token))
    }

    fn previous(&self, token: &SyntaxToken) -> Option<&'a SyntaxToken> {
        let i = self.index_of(token)?;
        i.checked_sub(1).map(|j| self.tokens[j])
    }

    fn next(&self, token: &SyntaxToken) -> Option<&'a SyntaxToken> {
        let i = self.index_of(token)?;
        self.tokens.get(i + 1).copied()
    }

    /// The whitespace that starts the line holding `pos`.
    fn line_indentation(&self, pos: usize) -> &'a str {
        let start = self.src[..pos].rfind(['\n', '\r']).map_or(0, |p| p + 1);
        let line = &self.src[start..];
        &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
    }

    fn columns(&self, ws: &str) -> usize {
        let tab = self.options.tab_width.max(1);
        ws.chars().fold(0, |col, c| if c == '\t' { col - col % tab + tab } else { col + 1 })
    }

    /// `CreateIndentationString`: tabs and spaces when `indent_style = tab`.
    fn indentation(&self, columns: usize) -> String {
        if self.options.indent_style == IndentStyle::Tab {
            let tab = self.options.tab_width.max(1);
            format!("{}{}", "\t".repeat(columns / tab), " ".repeat(columns % tab))
        } else {
            " ".repeat(columns)
        }
    }

    fn unit(&self) -> usize {
        self.options.indent_size
    }
}

// =============================================================================
// Analysis helpers
// =============================================================================

fn child_token(node: &SyntaxNode, kind: SyntaxKind) -> Option<&SyntaxToken> {
    node.child_tokens().find(|t| t.kind == kind)
}

fn is_comment(t: &SyntaxTrivia) -> bool {
    matches!(t.kind, SyntaxKind::SingleLineComment | SyntaxKind::MultiLineComment)
}

fn is_ws_or_eol(t: &SyntaxTrivia) -> bool {
    matches!(t.kind, SyntaxKind::Whitespace | SyntaxKind::EndOfLine)
}

fn is_directive(t: &SyntaxTrivia) -> bool {
    matches!(t.kind, SyntaxKind::PreprocessorDirective | SyntaxKind::DisabledText)
}

fn trivia_text(trivia: &[SyntaxTrivia]) -> String {
    trivia.iter().map(|t| t.text.as_str()).collect()
}

/// `CanOfferUseBlockBody`'s `fixesError`: an expression body the project's C# version does
/// not allow (none before C# 6; before C# 7, none with a `throw` expression and none of a
/// constructor or accessor) is reported to become a block whatever the preference.
fn fixes_error(cx: &Cx<'_>, decl: &SyntaxNode, target: Target) -> bool {
    let Some(parts) = arrow_parts(cx, decl) else { return false };
    !cx.options.language_at_least(60)
        || !cx.options.language_at_least(70)
            && (parts.is_throw || matches!(target, Target::Constructor | Target::Accessor))
}

fn language_allows(cx: &Cx<'_>, target: Target) -> bool {
    // `TryConvertToArrowExpressionBody`: C# 7, or C# 6 but for constructors and accessors.
    match target {
        Target::Constructor | Target::Accessor | Target::LocalFunction => cx.options.language_at_least(70),
        _ => cx.options.language_at_least(60),
    }
}

/// The expression a block body would become (`TryGetExpression`).
struct BodyExpression<'a> {
    statement: &'a SyntaxNode,
    /// First and last token of the expression (`throw` included for a throw statement).
    first: &'a SyntaxToken,
    last: &'a SyntaxToken,
    semicolon: &'a SyntaxToken,
    /// The statement is a `return`: its leading trivia moves to the expression when it has
    /// comments or directives.
    is_return: bool,
}

impl BodyExpression<'_> {
    /// The leading trivia of the expression in the expression body.
    fn leading(&self) -> &[SyntaxTrivia] {
        let stmt_first = self.statement.first_token().map_or(&[][..], |t| &t.leading_trivia[..]);
        if self.is_return && stmt_first.iter().any(|t| is_comment(t) || is_directive(t)) {
            stmt_first
        } else {
            &self.first.leading_trivia
        }
    }
}

fn body_expression<'a>(cx: &Cx<'_>, block: &'a SyntaxNode) -> Option<BodyExpression<'a>> {
    let statements: Vec<&SyntaxNode> = block.child_nodes().collect();
    let [statement] = statements[..] else { return None };
    let tokens: Vec<&SyntaxToken> = statement.tokens().collect();
    let semicolon = *tokens.last()?;
    if semicolon.kind != SyntaxKind::Semicolon || tokens.len() < 2 {
        return None;
    }
    let (first, is_return) = match statement.kind() {
        SyntaxKind::ExpressionStatement => (tokens[0], false),
        SyntaxKind::ReturnStatement if tokens.len() >= 3 => (tokens[1], true),
        SyntaxKind::ThrowStatement if tokens.len() >= 3 && cx.options.language_at_least(70) => (tokens[0], false),
        _ => return None,
    };
    Some(BodyExpression { statement, first, last: tokens[tokens.len() - 2], semicolon, is_return })
}

/// `IsOnSingleLine(expression, fullSpan: false)`: no line break between the start of the
/// first token and the end of the last one. A raw string literal that spans lines does not
/// count: only `StringLiteralToken` and `InterpolatedStringTextToken` are checked.
fn on_single_line(cx: &Cx<'_>, first: &SyntaxToken, last: &SyntaxToken) -> bool {
    let (Some(i), Some(j)) = (cx.index_of(first), cx.index_of(last)) else { return false };
    for (k, t) in cx.tokens.iter().enumerate().take(j + 1).skip(i) {
        if k > i && t.leading_trivia.iter().any(|tr| tr.text.contains(['\n', '\r'])) {
            return false;
        }
        if k < j && t.trailing_trivia.iter().any(|tr| tr.text.contains(['\n', '\r'])) {
            return false;
        }
        let raw = t.kind == SyntaxKind::StringLiteral && t.text.starts_with("\"\"\"");
        if !raw && t.text.contains(['\n', '\r']) {
            return false;
        }
    }
    true
}

/// `if`, `elif`, `else` or `endif` for a conditional directive.
fn conditional_kind(t: &SyntaxTrivia) -> Option<&'static str> {
    if t.kind != SyntaxKind::PreprocessorDirective {
        return None;
    }
    let s = t.text.trim_start().strip_prefix('#')?.trim_start();
    ["if", "elif", "else", "endif"].into_iter().find(|k| {
        s.strip_prefix(k).is_some_and(|rest| rest.chars().next().is_none_or(|c| !c.is_alphanumeric() && c != '_'))
    })
}

/// `HasAcceptableDirectiveShape`: the statement may sit in an `#if`/`#elif`/`#else`/`#endif`
/// chain wholly inside the block, whose other branches each hold one statement. Other
/// directives (`#pragma`, `#region`) do not matter.
fn acceptable_directive_shape(cx: &Cx<'_>, body: &BodyExpression<'_>, open: &SyntaxToken, close: &SyntaxToken) -> bool {
    let Some(stmt_first) = body.statement.first_token() else { return false };
    let leading: Vec<&SyntaxTrivia> = stmt_first.leading_trivia.iter().filter(|t| conditional_kind(t).is_some()).collect();
    let close_directives: Vec<&SyntaxTrivia> =
        close.leading_trivia.iter().filter(|t| conditional_kind(t).is_some()).collect();
    let Some(&first) = leading.first() else {
        return close_directives.is_empty();
    };
    if leading.iter().any(|t| conditional_kind(t) == Some("endif")) {
        return false;
    }
    // The conditional directives of the document, in order, with their token's trivia.
    let mut all: Vec<(&SyntaxTrivia, &[SyntaxTrivia], usize)> = Vec::new();
    for t in &cx.tokens {
        for (i, tr) in t.leading_trivia.iter().enumerate() {
            if conditional_kind(tr).is_some() {
                all.push((tr, &t.leading_trivia[..], i));
            }
        }
    }
    let Some(index) = all.iter().position(|(t, _, _)| t.range.start == first.range.start) else { return false };
    // `GetMatchingConditionalDirectives`: back to the `#if`, then forward to the `#endif`.
    let mut start = index;
    if conditional_kind(first) != Some("if") {
        let mut depth = 0;
        loop {
            if start == 0 {
                return false;
            }
            start -= 1;
            match conditional_kind(all[start].0) {
                Some("endif") => depth += 1,
                Some("if") if depth == 0 => break,
                Some("if") => depth -= 1,
                _ => {}
            }
        }
    }
    let mut chain = vec![start];
    let mut depth = 0;
    for (j, entry) in all.iter().enumerate().skip(start + 1) {
        match conditional_kind(entry.0) {
            Some("if") => depth += 1,
            Some("endif") if depth == 0 => {
                chain.push(j);
                break;
            }
            Some("endif") => depth -= 1,
            Some(_) if depth == 0 => chain.push(j),
            _ => {}
        }
    }
    let first_directive = all[chain[0]].0;
    let last_directive = all[*chain.last().unwrap_or(&start)].0;
    if first_directive.range.start <= open.range.start
        || last_directive.range.end >= close.range.end
        || last_directive.range.end <= stmt_first.range.start
    {
        return false;
    }
    let kinds: Vec<&str> = chain.iter().filter_map(|&j| conditional_kind(all[j].0)).collect();
    let n = kinds.len();
    if n < 3
        || kinds[0] != "if"
        || kinds[n - 2] != "else"
        || kinds[n - 1] != "endif"
        || kinds[1..n - 2].iter().any(|&k| k != "elif")
    {
        return false;
    }
    // The disabled text of each branch must parse as one statement.
    for &j in &chain {
        let (_, list, i) = all[j];
        let disabled = list[i + 1..].iter().take(2).find(|t| t.kind != SyntaxKind::EndOfLine);
        if let Some(d) = disabled.filter(|t| t.kind == SyntaxKind::DisabledText)
            && !parses_as_one_statement(&d.text)
        {
            return false;
        }
    }
    close_directives.iter().all(|d| chain.iter().any(|&j| all[j].0.range.start == d.range.start))
}

/// `SyntaxFactory.ParseStatement(text)` has no errors.
fn parses_as_one_statement(text: &str) -> bool {
    let source = format!("class __C {{ void __M() {{\n{text}\n}} }}");
    let parse = csfmt_syntax::parse_with_symbols(&source, Some(&[]));
    if !parse.errors().is_empty() {
        return false;
    }
    let root = parse.syntax();
    root.descendants()
        .find(|n| n.kind() == SyntaxKind::Block)
        .is_some_and(|b| b.child_nodes().count() == 1)
}

/// The trivia of the close brace that the `;` takes: all but whitespace and line breaks,
/// a directive with its line break (Roslyn's directive trivia ends with it).
fn kept_close_trivia(close: &SyntaxToken) -> Vec<SyntaxTrivia> {
    let mut out: Vec<SyntaxTrivia> = Vec::new();
    for t in &close.leading_trivia {
        if t.kind == SyntaxKind::EndOfLine
            && let Some(prev) = out.last_mut()
            && prev.kind == SyntaxKind::PreprocessorDirective
            && !prev.text.ends_with(['\n', '\r'])
        {
            prev.text.push_str(&t.text);
            continue;
        }
        if !is_ws_or_eol(t) {
            out.push(t.clone());
        }
    }
    out
}

/// `GetSingleGetAccessor`: the accessor list holds one `get` accessor without attributes.
fn single_get_accessor(accessor_list: &SyntaxNode) -> Option<&SyntaxNode> {
    let accessors: Vec<&SyntaxNode> = accessor_list.children_by_kind(SyntaxKind::AccessorDeclaration).collect();
    let [accessor] = accessors[..] else { return None };
    let keyword = accessor_keyword(accessor)?;
    (keyword.text == "get" && accessor.first_child_by_kind(SyntaxKind::AttributeList).is_none()).then_some(accessor)
}

fn accessor_keyword(accessor: &SyntaxNode) -> Option<&SyntaxToken> {
    accessor
        .child_tokens()
        .find(|t| matches!(t.text.as_str(), "get" | "set" | "init" | "add" | "remove"))
}

/// Whether the property helper would report the property (to an expression body): then the
/// analyzer does not report its accessors.
fn property_reported(cx: &Cx<'_>, property: &SyntaxNode) -> bool {
    let (id, option, pref) = match property.kind() {
        SyntaxKind::PropertyDeclaration => {
            ("IDE0025", "csharp_style_expression_bodied_properties", cx.options.expression_bodied_properties)
        }
        SyntaxKind::IndexerDeclaration => {
            ("IDE0026", "csharp_style_expression_bodied_indexers", cx.options.expression_bodied_indexers)
        }
        _ => return false,
    };
    if cx.options.effective_rule_severity(id, Some(option)) == Severity::None
        || !matches!(pref, ExpressionBodyPreference::True | ExpressionBodyPreference::WhenOnSingleLine)
    {
        return false;
    }
    property_expression(cx, property, pref).is_some()
}

// =============================================================================
// Block body -> expression body
// =============================================================================

/// What a property or indexer's expression body is made of.
struct PropertyExpression<'a> {
    accessor_list: &'a SyntaxNode,
    first: &'a SyntaxToken,
    last: &'a SyntaxToken,
    /// The expression's leading trivia.
    leading: Vec<SyntaxTrivia>,
    /// The trivia the `;` ends with before the declaration's trailing trivia.
    semicolon_trailing: Vec<SyntaxTrivia>,
    /// Leading trivia of the `=>` (the get accessor's, when it has comments).
    arrow_leading: Option<Vec<SyntaxTrivia>>,
}

fn property_expression<'a>(
    cx: &Cx<'_>,
    property: &'a SyntaxNode,
    pref: ExpressionBodyPreference,
) -> Option<PropertyExpression<'a>> {
    if property.first_child_by_kind(SyntaxKind::ArrowExpressionClause).is_some() {
        return None;
    }
    let accessor_list = property.first_child_by_kind(SyntaxKind::AccessorList)?;
    // `X Prop { ... } = ...;`: an expression-bodied property has no initializer.
    let mut after_list = false;
    for child in property.children() {
        if child.as_node().is_some_and(|n| std::ptr::eq(n, accessor_list)) {
            after_list = true;
        } else if after_list && child.as_token().is_some_and(|t| t.text == "=") {
            return None;
        }
    }
    let accessor = single_get_accessor(accessor_list)?;
    if !cx.options.language_at_least(60) {
        return None;
    }
    if let Some(block) = accessor.first_child_by_kind(SyntaxKind::Block) {
        let body = body_expression(cx, block)?;
        let close = block.last_token()?;
        if pref == ExpressionBodyPreference::WhenOnSingleLine && !on_single_line(cx, body.first, body.last) {
            return None;
        }
        if !acceptable_directive_shape(cx, &body, block.first_token()?, close) {
            return None;
        }
        let accessor_leading = &accessor.first_token()?.leading_trivia;
        let arrow_leading = accessor_leading.iter().any(|t| !is_ws_or_eol(t)).then(|| accessor_leading.clone());
        let mut semicolon_trailing = body.semicolon.trailing_trivia.clone();
        semicolon_trailing.extend(kept_close_trivia(close));
        Some(PropertyExpression {
            accessor_list,
            first: body.first,
            last: body.last,
            leading: body.leading().to_vec(),
            semicolon_trailing,
            arrow_leading,
        })
    } else {
        let arrow = accessor.first_child_by_kind(SyntaxKind::ArrowExpressionClause)?;
        let tokens: Vec<&SyntaxToken> = arrow.tokens().collect();
        let (first, last) = (*tokens.get(1)?, *tokens.last()?);
        if pref == ExpressionBodyPreference::WhenOnSingleLine && !on_single_line(cx, first, last) {
            return None;
        }
        let semicolon = child_token(accessor, SyntaxKind::Semicolon)?;
        Some(PropertyExpression {
            accessor_list,
            first,
            last,
            leading: first.leading_trivia.clone(),
            semicolon_trailing: semicolon.trailing_trivia.clone(),
            arrow_leading: None,
        })
    }
}

/// The parts of the expression body a declaration's body becomes.
struct ExprBody<'a> {
    /// The token before the removed body (`)`, the property name, the accessor keyword).
    before_body: &'a SyntaxToken,
    /// Leading trivia of the new `=>`: the get accessor's when it has comments.
    arrow_leading: Option<Vec<SyntaxTrivia>>,
    /// Leading trivia of the expression.
    expr_leading: Vec<SyntaxTrivia>,
    first: &'a SyntaxToken,
    last: &'a SyntaxToken,
    /// Trailing trivia of the `;`, before the declaration's trailing trivia is added.
    semicolon_trailing: Vec<SyntaxTrivia>,
    /// The declaration's last token, whose trailing trivia the `;` takes.
    decl_last: &'a SyntaxToken,
}

/// `TryConvertToExpressionBody` on the block body of `decl`.
fn block_expression_body<'a>(
    cx: &Cx<'a>,
    decl: &'a SyntaxNode,
    target: Target,
    pref: ExpressionBodyPreference,
) -> Option<ExprBody<'a>> {
    if !language_allows(cx, target) || decl.first_child_by_kind(SyntaxKind::ArrowExpressionClause).is_some() {
        return None;
    }
    let block = decl.first_child_by_kind(SyntaxKind::Block)?;
    let body = body_expression(cx, block)?;
    let open = block.first_token()?;
    let close = block.last_token()?;
    if pref == ExpressionBodyPreference::WhenOnSingleLine && !on_single_line(cx, body.first, body.last) {
        return None;
    }
    if !acceptable_directive_shape(cx, &body, open, close) {
        return None;
    }
    // A get accessor's comments go before the `=>`.
    let arrow_leading = if target == Target::Accessor && accessor_keyword(decl).is_some_and(|k| k.text == "get") {
        let leading = &decl.first_token()?.leading_trivia;
        leading.iter().any(|t| !is_ws_or_eol(t)).then(|| leading.clone())
    } else {
        None
    };
    let mut semicolon_trailing = body.semicolon.trailing_trivia.clone();
    semicolon_trailing.extend(kept_close_trivia(close));
    Some(ExprBody {
        before_body: cx.previous(open)?,
        arrow_leading,
        expr_leading: body.leading().to_vec(),
        first: body.first,
        last: body.last,
        semicolon_trailing,
        decl_last: decl.last_token()?,
    })
}

fn to_expression(
    cx: &Cx<'_>,
    node: &SyntaxNode,
    parents: &[&SyntaxNode],
    target: Target,
    pref: ExpressionBodyPreference,
) -> Option<Fix> {
    let eb = match target {
        Target::Property | Target::Indexer => {
            let pe = property_expression(cx, node, pref)?;
            ExprBody {
                before_body: cx.previous(pe.accessor_list.first_token()?)?,
                arrow_leading: pe.arrow_leading,
                expr_leading: pe.leading,
                first: pe.first,
                last: pe.last,
                semicolon_trailing: pe.semicolon_trailing,
                decl_last: node.last_token()?,
            }
        }
        _ => block_expression_body(cx, node, target, pref)?,
    };
    let start = node.first_token()?.range.start;
    let indent = cx.indentation(decl_indentation(cx, node, parents));
    let mut outdented = Vec::new();
    let text = expression_body_text(cx, node, &eb, &indent, &mut outdented)?;
    Some(Fix {
        start,
        end: eb.decl_last.full_range().end,
        text,
        format_end: cx.next(eb.decl_last).map_or(cx.src.len(), |t| t.range.start),
        extra_format: None,
        pinned: outdented.clone(),
        pinned_original: Vec::new(),
        outdented,
    })
}

/// The declaration with `=> expression;` in place of its body (`Update` with
/// `useExpressionBody`), laid out as the cleanup formats it: from the start of its first
/// token to the end of its trailing trivia.
///
/// With `indent_size = tab`, Roslyn's formatter cannot parse the size and indents by 4
/// columns (`ROSLYN_INDENT_SIZE_FOR_TAB`), but the cleanup puts the comment lines the fix
/// writes after a new `=>` (and the line after them) `tab_width` columns past the
/// formatted declaration (FluentValidation, `tab_width = 2`: three tabs, not four). Those
/// gaps go to `outdented` (offsets in the text of the tokens after them), for the cleanup.
fn expression_body_text(
    cx: &Cx<'_>,
    decl: &SyntaxNode,
    eb: &ExprBody<'_>,
    indent: &str,
    outdented: &mut Vec<usize>,
) -> Option<String> {
    let start = decl.first_token()?.range.start;
    let o = cx.options;
    let tab_sized = o.indent_size_is_tab && o.indent_size > o.tab_width;
    let inner = format!("{indent}{}", cx.indentation(cx.unit()));
    let nl = cx.newline;

    // `;` trailing: its own trivia without line breaks, then the declaration's.
    let mut trailing: Vec<SyntaxTrivia> =
        eb.semicolon_trailing.iter().filter(|t| t.kind != SyntaxKind::EndOfLine).cloned().collect();
    trailing.extend(eb.decl_last.trailing_trivia.iter().cloned());

    // `TransferTrailingCommentsToAfterExpressionBody`: comments after the signature move
    // after the `;` unless the arrow has comments of its own.
    let mut before_trailing = eb.before_body.trailing_trivia.clone();
    let arrow_has_comment = eb.arrow_leading.as_ref().is_some_and(|l| l.iter().any(is_comment));
    if !arrow_has_comment && let Some(last_comment) = before_trailing.iter().rposition(is_comment) {
        let mut moved: Vec<SyntaxTrivia> = before_trailing[..=last_comment].to_vec();
        before_trailing.clear();
        moved.extend(trailing);
        trailing = moved;
    }

    let mut text = String::new();
    text.push_str(&cx.src[start..eb.before_body.range.end]);
    if let Some(last) = before_trailing.iter().rposition(is_comment) {
        text.push_str(&trivia_text(&before_trailing[..=last]));
    }
    match &eb.arrow_leading {
        Some(leading) if decl.kind() == SyntaxKind::AccessorDeclaration => {
            // The accessor keeps its comments and the `=>` gets them too; wrapping is
            // suppressed in the property, so they stay as they are.
            text.push_str(&trivia_text(&before_trailing));
            text.push_str(&trivia_text(leading));
        }
        Some(leading) if leading.iter().any(is_comment) => {
            for c in leading.iter().filter(|t| is_comment(t)) {
                text.push_str(nl);
                text.push_str(&inner);
                text.push_str(&c.text);
            }
            text.push_str(nl);
            text.push_str(&inner);
            if tab_sized {
                outdented.push(text.len());
            }
        }
        _ => text.push(' '),
    }
    text.push_str(&new_token("=>"));
    if eb.expr_leading.iter().any(is_directive) {
        // The `return`'s directives: on their own lines, the rest as it is.
        let from = eb.expr_leading.iter().position(|t| !is_ws_or_eol(t)).unwrap_or(0);
        text.push_str(nl);
        text.push_str(&trivia_text(&eb.expr_leading[from..]));
    } else if eb.expr_leading.iter().any(is_comment) {
        // Each comment on its own line, the expression on the next; the blank lines between
        // them (and after the `{`) stay.
        let mut breaks = 1;
        for t in eb.expr_leading.iter() {
            if t.kind == SyntaxKind::EndOfLine {
                breaks += 1;
            } else if is_comment(t) {
                text.push_str(&nl.repeat(breaks.max(1)));
                text.push_str(&inner);
                text.push_str(&t.text);
                breaks = 0;
            }
        }
        text.push_str(&nl.repeat(breaks.max(1)));
        text.push_str(&inner);
        if tab_sized {
            outdented.push(text.len());
        }
    } else {
        text.push(' ');
    }
    text.push_str(&cx.src[eb.first.range.start..eb.last.range.end]);
    text.push(';');
    if decl.kind() == SyntaxKind::AccessorDeclaration {
        push_without_trailing_whitespace(&mut text, &trailing, nl);
    } else {
        // The whitespace before a line break stays for the cleanup, which formats the gap
        // up to the next member: removing it rebuilds the whole gap, the next member's
        // leading line breaks included, with the configured newline.
        push_keeping_line_ends(&mut text, &trailing, nl);
    }
    Some(text)
}

// =============================================================================
// Expression body -> block body
// =============================================================================

/// A declaration converted to a block body in this pass.
struct BlockInfo {
    /// Start of the declaration's last original token (its `;`).
    last_token_start: usize,
    /// Column of the new `}` that starts the declaration's last line, after formatting.
    close_column: usize,
    /// That `}` starts a line in the fixed tree (the `;` before it ends with a line break).
    close_starts_line: bool,
}

/// The parts of a declaration's expression body.
struct ArrowParts<'a> {
    arrow_token: &'a SyntaxToken,
    before_arrow: &'a SyntaxToken,
    first: &'a SyntaxToken,
    last: &'a SyntaxToken,
    semicolon: &'a SyntaxToken,
    is_throw: bool,
}

fn arrow_parts<'a>(cx: &Cx<'a>, decl: &'a SyntaxNode) -> Option<ArrowParts<'a>> {
    let arrow = decl.first_child_by_kind(SyntaxKind::ArrowExpressionClause)?;
    let tokens: Vec<&SyntaxToken> = arrow.tokens().collect();
    let arrow_token = *tokens.first()?;
    let first = *tokens.get(1)?;
    let last = *tokens.last()?;
    let semicolon = cx.next(last)?;
    if semicolon.kind != SyntaxKind::Semicolon {
        return None;
    }
    // `TryConvertToStatement`: not with directives before the expression.
    if first.leading_trivia.iter().any(is_directive) {
        return None;
    }
    let is_throw = arrow.child_nodes().next().is_some_and(|n| n.kind() == SyntaxKind::ThrowExpression)
        || first.kind == SyntaxKind::Keyword && first.text == "throw";
    Some(ArrowParts { arrow_token, before_arrow: cx.previous(arrow_token)?, first, last, semicolon, is_throw })
}

fn create_return(cx: &Cx<'_>, decl: &SyntaxNode, target: Target) -> Option<bool> {
    Some(match target {
        Target::Constructor => false,
        Target::Accessor => accessor_keyword(decl).is_some_and(|k| k.text == "get"),
        Target::Method | Target::LocalFunction => returns_value(cx, decl)?,
        _ => true,
    })
}

fn to_block(
    cx: &Cx<'_>,
    node: &SyntaxNode,
    parents: &[&SyntaxNode],
    target: Target,
    blocks: &mut Vec<BlockInfo>,
) -> Option<Fix> {
    let parts = arrow_parts(cx, node)?;
    let create_return = create_return(cx, node, target)?;
    let decl_first = node.first_token()?;
    let start = decl_first.range.start;
    let indent = decl_indentation(cx, node, parents);

    // Continuation lines keep their position relative to the first token of the line they
    // hang from in the fixed (unformatted) tree, where the new `{` and statement follow the
    // signature on its line (or start a line when the `=>` did), and where this declaration
    // follows the new `}` of a declaration fixed before it in this pass.
    let after_new_close = cx
        .previous(decl_first)
        .and_then(|p| blocks.iter().find(|b| b.last_token_start == p.range.start))
        .filter(|_| !decl_first.leading_trivia.iter().any(|t| t.kind == SyntaxKind::EndOfLine));
    let signature_shift = after_new_close.map_or(0, |b| if b.close_starts_line { b.close_column } else { 0 });
    let arrow_starts_line = parts.before_arrow.trailing_trivia.iter().any(|t| t.kind == SyntaxKind::EndOfLine);
    let body_shift = if arrow_starts_line { indent } else { signature_shift };

    let (mut text, close_column) = match top_level_one_line_block(cx, node, parents, &parts, create_return) {
        Some(text) => (text, indent),
        None => block_body_text(cx, node, target, &parts, create_return, indent, signature_shift, body_shift),
    };
    blocks.push(BlockInfo {
        last_token_start: parts.semicolon.range.start,
        close_column,
        close_starts_line: parts.semicolon.trailing_trivia.iter().any(|t| t.kind == SyntaxKind::EndOfLine),
    });
    let next = cx.next(parts.semicolon);
    let mut end = parts.semicolon.full_range().end;
    let mut pinned = Vec::new();
    // A local function's `;` line break ends the new `}`'s line too: the gap after the `}`
    // is that line break and the next statement's leading trivia, which the cleanup gives a
    // blank line only when it has fewer than two line breaks. (Before the end of the file,
    // the cleanup removes it.)
    if target == Target::LocalFunction
        && next.is_some_and(|t| t.kind != SyntaxKind::Eof)
        && let Some(eol) = parts.semicolon.trailing_trivia.iter().find(|t| t.kind == SyntaxKind::EndOfLine)
    {
        text.push_str(&eol.text);
    }
    // Between two members, the line breaks after the new `}`
    // (`ElasticTriviaFormattingRule.GetAdjustNewLinesOperationBetweenMembers`).
    if target != Target::LocalFunction
        && let Some(next) = next
        && let Some(gap) = gap_after_member_close(cx, next, indent)
    {
        end = next.range.start;
        text.push_str(&gap);
        pinned.push(text.len());
    }
    Some(Fix {
        start,
        end,
        text,
        format_end: next.map_or(cx.src.len(), |t| t.range.start),
        extra_format: None,
        pinned,
        pinned_original: Vec::new(),
        outdented: Vec::new(),
    })
}

/// A local function that is a top-level statement written on one line, with no line break
/// after its `;`: its `GlobalStatement` is a member `SuppressFormattingRule` keeps on one
/// line, so the new block stays there (`int F(int x) { return x; }`). With a line break
/// after the `;` (which moves to the new `}`), the block is laid out on lines. `None` for
/// any other declaration, or with comments. Verified with `dotnet format style`.
fn top_level_one_line_block(
    cx: &Cx<'_>,
    decl: &SyntaxNode,
    parents: &[&SyntaxNode],
    parts: &ArrowParts<'_>,
    create_return: bool,
) -> Option<String> {
    if decl.kind() != SyntaxKind::LocalFunctionStatement
        || parents.last().map(|p| p.kind()) != Some(SyntaxKind::CompilationUnit)
    {
        return None;
    }
    let start = decl.first_token()?.range.start;
    let end = parts.semicolon.range.start;
    let (Some(i), Some(j)) = (cx.index_of(decl.first_token()?), cx.index_of(parts.semicolon)) else {
        return None;
    };
    let inner = cx.tokens[i..=j].iter().enumerate().any(|(k, t)| {
        let leading = if k == 0 { &[][..] } else { &t.leading_trivia[..] };
        let trailing = if k + i == j { &[][..] } else { &t.trailing_trivia[..] };
        leading.iter().chain(trailing).any(|tr| !is_ws_or_eol(tr) || tr.text.contains(['\n', '\r']))
    });
    if inner
        || cx.src[start..end].contains(['\n', '\r'])
        || parts.semicolon.trailing_trivia.iter().any(|t| !is_ws_or_eol(t) || t.kind == SyntaxKind::EndOfLine)
    {
        return None;
    }
    let ret = if create_return && !parts.is_throw { format!("{} ", new_token("return")) } else { String::new() };
    Some(format!(
        "{} {} {ret}{}; {}{}",
        &cx.src[start..parts.before_arrow.range.end],
        new_token("{"),
        &cx.src[parts.first.range.start..parts.last.range.end],
        new_token("}"),
        trivia_text(&parts.semicolon.trailing_trivia),
    ))
}

/// The declaration with a block body in place of its expression body (`Update` without
/// `useExpressionBody`), laid out as the cleanup formats it, from the start of its first
/// token to the end of the trailing trivia of its old `;`. Also returns the column of the
/// `}` that starts its last line.
#[allow(clippy::too_many_arguments)]
fn block_body_text(
    cx: &Cx<'_>,
    decl: &SyntaxNode,
    target: Target,
    parts: &ArrowParts<'_>,
    create_return: bool,
    indent: usize,
    signature_shift: usize,
    body_shift: usize,
) -> (String, usize) {
    let start = decl.first_token().map_or(parts.arrow_token.range.start, |t| t.range.start);
    let nl = cx.newline;
    let unit = cx.unit();
    let nlb = &cx.options.new_line_before_open_brace;
    let property = matches!(target, Target::Property | Target::Indexer);
    let body_indent = if property { indent + 2 * unit } else { indent + unit };

    let mut text = String::new();
    // The attribute lines and the line of the first token after them keep their place: only
    // the continuation lines of the signature hang from the new `}` before it.
    let header = decl
        .child_nodes()
        .filter(|n| n.kind() == SyntaxKind::AttributeList)
        .last()
        .and_then(|list| cx.next(list.last_token()?))
        .map_or(start, |t| t.range.start)
        .clamp(start, parts.before_arrow.range.end);
    text.push_str(&cx.src[start..header]);
    push_shifted(cx, &mut text, &cx.src[header..parts.before_arrow.range.end], signature_shift);
    // The comments after the signature stay there.
    let after_signature = &parts.before_arrow.trailing_trivia;
    let line_comment_after = after_signature.iter().any(|t| t.kind == SyntaxKind::SingleLineComment);
    if let Some(last) = after_signature.iter().rposition(is_comment) {
        text.push_str(&trivia_text(&after_signature[..=last]));
    }
    let open_brace = |text: &mut String, new_line: bool, col: usize| {
        if new_line || line_comment_after {
            text.push_str(nl);
            text.push_str(&cx.indentation(col));
        } else {
            text.push(' ');
        }
        text.push_str(&new_token("{"));
        text.push_str(nl);
    };

    // The statement, after the comments around the `=>` and before the expression.
    let mut statement = cx.indentation(body_indent);
    let comments = parts
        .arrow_token
        .leading_trivia
        .iter()
        .chain(&parts.arrow_token.trailing_trivia)
        .chain(&parts.first.leading_trivia)
        .filter(|t| is_comment(t));
    for c in comments {
        statement.push_str(&c.text);
        statement.push_str(nl);
        statement.push_str(&cx.indentation(body_indent));
    }
    if create_return && !parts.is_throw {
        statement.push_str(&new_token("return"));
        statement.push(' ');
    }
    push_shifted(cx, &mut statement, &cx.src[parts.first.range.start..parts.last.range.end], body_shift);
    statement.push(';');
    if parts.semicolon.trailing_trivia.iter().any(|t| t.kind == SyntaxKind::EndOfLine) {
        statement.push_str(&trivia_text(&parts.semicolon.trailing_trivia));
    } else {
        statement.push_str(nl);
    }

    if property {
        let flag = if target == Target::Indexer { nlb.indexers } else { nlb.properties };
        open_brace(&mut text, flag, indent);
        text.push_str(&cx.indentation(indent + unit));
        text.push_str(&new_token("get"));
        let accessor_brace = |text: &mut String| {
            if nlb.accessors {
                text.push_str(nl);
                text.push_str(&cx.indentation(indent + unit));
            } else {
                text.push(' ');
            }
            text.push_str(&new_token("{"));
            text.push_str(nl);
        };
        accessor_brace(&mut text);
        text.push_str(&statement);
        text.push_str(&cx.indentation(indent + unit));
        text.push_str(&new_token("}"));
        text.push_str(nl);
        text.push_str(&cx.indentation(indent));
        text.push_str(&new_token("}"));
        (text, indent + unit)
    } else {
        let flag = match target {
            Target::Accessor => nlb.accessors,
            Target::LocalFunction => nlb.local_functions,
            _ => nlb.methods,
        };
        open_brace(&mut text, flag, indent);
        text.push_str(&statement);
        text.push_str(&cx.indentation(indent));
        text.push_str(&new_token("}"));
        (text, indent)
    }
}

// =============================================================================
// Accessors
// =============================================================================

/// IDE0027 on the accessors of one accessor list. The fix annotates the changed accessors
/// and their accessor list with `Formatter.Annotation`.
fn accessor_list_fix(
    cx: &Cx<'_>,
    list: &SyntaxNode,
    parents: &[&SyntaxNode],
    pref: ExpressionBodyPreference,
    generated: &dyn Fn(&SyntaxNode) -> bool,
) -> Option<Fix> {
    let owner = *parents.last()?;
    if !matches!(
        owner.kind(),
        SyntaxKind::PropertyDeclaration | SyntaxKind::IndexerDeclaration | SyntaxKind::EventDeclaration
    ) {
        return None;
    }
    // The analyzer does not report an accessor whose property or indexer it reports.
    if property_reported(cx, owner) {
        return None;
    }
    let accessors: Vec<&SyntaxNode> = list.children_by_kind(SyntaxKind::AccessorDeclaration).collect();
    let open = list.first_token()?;
    let close = list.last_token()?;
    let before_open = cx.previous(open)?;
    let nl = cx.newline;
    let unit = cx.unit();

    if pref == ExpressionBodyPreference::False
        || accessors.iter().any(|&a| !generated(a) && fixes_error(cx, a, Target::Accessor))
    {
        let indent = decl_indentation(cx, owner, &parents[..parents.len() - 1]);
        let mut converted: Vec<Option<String>> = Vec::new();
        // The previous accessor got a new `}` and its `;` ended the line.
        let mut after_new_close_line = false;
        for &accessor in &accessors {
            let parts = arrow_parts(cx, accessor);
            let text = match (&parts, create_return(cx, accessor, Target::Accessor)) {
                (Some(parts), Some(ret)) if !generated(accessor) => {
                    // As for members (`to_block`): in the fixed tree an accessor that follows a
                    // new `}` on its line hangs from that `}`, which the cleanup puts at the
                    // accessors' indentation; its continuation lines move with it.
                    let first = accessor.first_token()?;
                    let signature_shift = if after_new_close_line
                        && !first.leading_trivia.iter().any(|t| t.kind == SyntaxKind::EndOfLine)
                    {
                        indent + unit
                    } else {
                        0
                    };
                    let arrow_starts_line =
                        parts.before_arrow.trailing_trivia.iter().any(|t| t.kind == SyntaxKind::EndOfLine);
                    let body_shift = if arrow_starts_line { indent + unit } else { signature_shift };
                    let ret = block_body_text(
                        cx,
                        accessor,
                        Target::Accessor,
                        parts,
                        ret,
                        indent + unit,
                        signature_shift,
                        body_shift,
                    );
                    Some(ret.0)
                }
                _ => None,
            };
            after_new_close_line = text.is_some()
                && parts.is_some_and(|p| p.semicolon.trailing_trivia.iter().any(|t| t.kind == SyntaxKind::EndOfLine));
            converted.push(text);
        }
        if converted.iter().all(Option::is_none) {
            return None;
        }
        let nlb = &cx.options.new_line_before_open_brace;
        let flag = match owner.kind() {
            SyntaxKind::IndexerDeclaration => nlb.indexers,
            SyntaxKind::EventDeclaration => nlb.events,
            _ => nlb.properties,
        };
        let mut text = String::new();
        let after = &before_open.trailing_trivia;
        if let Some(last) = after.iter().rposition(is_comment) {
            text.push_str(&trivia_text(&after[..=last]));
        }
        if flag || after.iter().any(|t| t.kind == SyntaxKind::SingleLineComment) {
            text.push_str(&line_breaks(&cx.src[before_open.range.end..open.range.start], 1, 1, nl));
            text.push_str(&cx.indentation(indent));
        } else {
            text.push(' ');
        }
        text.push('{');
        let mut previous_new_close = false;
        let mut previous_end = open.range.end;
        // The gaps after a new `}` keep the line breaks written here.
        let mut pinned = Vec::new();
        for (accessor, conv) in accessors.iter().zip(&converted) {
            let first = accessor.first_token()?;
            // After a new `}`: a blank line, from the accessor's leading trivia (the old `;`
            // takes its trailing trivia into the block); elsewhere the gap keeps its blank lines.
            // A changed accessor after one whose body is a block that stays gets a blank line
            // too, unless comments are in the way.
            let after_block = conv.is_some()
                && previous_end != open.range.end
                && cx.src[..previous_end].ends_with('}')
                && cx.src[previous_end..first.range.start].trim().is_empty();
            let (gap_start, min, max) = if previous_new_close {
                (first.full_range().start, 2, 2)
            } else if after_block {
                (previous_end, 2, usize::MAX)
            } else {
                (previous_end, 1, usize::MAX)
            };
            text.push_str(&line_breaks(&cx.src[gap_start..first.range.start], min, max, nl));
            previous_end = accessor.last_token()?.range.end;
            text.push_str(&cx.indentation(indent + unit));
            if previous_new_close {
                pinned.push(text.len());
            }
            for c in first.leading_trivia.iter().filter(|t| is_comment(t)) {
                text.push_str(&c.text);
                text.push_str(nl);
                text.push_str(&cx.indentation(indent + unit));
            }
            match conv {
                Some(t) => {
                    // Without the trailing line break of the old `;`.
                    let t = t.trim_end_matches(|c: char| c.is_whitespace());
                    text.push_str(t);
                }
                None => {
                    let last = accessor.last_token()?;
                    text.push_str(&cx.src[first.range.start..last.range.end]);
                    let trailing = &last.trailing_trivia;
                    if let Some(l) = trailing.iter().rposition(is_comment) {
                        text.push_str(&trivia_text(&trailing[..=l]));
                    }
                }
            }
            previous_new_close = conv.is_some();
        }
        let (gap_start, max) =
            if previous_new_close { (close.full_range().start, 1) } else { (previous_end, usize::MAX) };
        text.push_str(&line_breaks(&cx.src[gap_start..close.range.start], 1, max, nl));
        text.push_str(&cx.indentation(indent));
        if previous_new_close {
            pinned.push(text.len());
        }
        text.push('}');
        return Some(Fix {
            start: before_open.range.end,
            end: close.range.end,
            text,
            format_end: cx.next(close).map_or(cx.src.len(), |t| t.range.start),
            extra_format: Some((open.range.start, close.range.start)),
            pinned,
            // The accessor list's `}` is the original one: no blank line after it.
            pinned_original: cx.next(close).map(|t| t.range.start).into_iter().collect(),
            outdented: Vec::new(),
        });
    }

    // To expression bodies.
    let mut converted = Vec::new();
    for &accessor in &accessors {
        if generated(accessor) {
            converted.push(None);
            continue;
        }
        let text = block_expression_body(cx, accessor, Target::Accessor, pref).and_then(|eb| {
            let start = accessor.first_token()?.range.start;
            expression_body_text(cx, accessor, &eb, cx.line_indentation(start), &mut Vec::new())
        });
        converted.push(text);
    }
    if converted.iter().all(Option::is_none) {
        return None;
    }
    // When no accessor keeps a block body, the property's elastic trivia makes
    // `ElasticTriviaFormattingRule` suppress wrapping in it: the gaps before the changed
    // accessors (elastic) become one space.
    let all_bodiless = accessors
        .iter()
        .zip(&converted)
        .all(|(a, c)| c.is_some() || a.first_child_by_kind(SyntaxKind::Block).is_none());
    let keywords_break = accessors.iter().all(|a| {
        accessor_keyword(a).is_some_and(|k| k.trailing_trivia.iter().any(|t| t.kind == SyntaxKind::EndOfLine))
    });
    let mut text = String::new();
    let mut pinned = Vec::new();
    let mut pos = open.range.end;
    for (i, (accessor, conv)) in accessors.iter().zip(&converted).enumerate() {
        let first = accessor.first_token()?;
        let last = accessor.last_token()?;
        // The gap before the accessor: the previous token's trailing trivia (already written
        // for a changed accessor) and the accessor's leading trivia.
        let gap_start = if i == 0 || converted[i - 1].is_none() { pos } else { first.full_range().start };
        let gap = &cx.src[gap_start..first.range.start];
        let previous_ends_with_comment = i > 0 && ends_with_comment(accessors[i - 1]);
        let collapse = conv.is_some()
            && all_bodiless
            && !previous_ends_with_comment
            && !gap.chars().any(|c| !c.is_whitespace())
            && if i == 0 { !keywords_break } else { count_breaks(&text_tail_gap(&text, gap)) < 2 };
        // A changed accessor after one whose block body stays gets a blank line before it,
        // unless comments are in the way (as for a new block accessor after a block one).
        let after_block = conv.is_some()
            && i > 0
            && converted[i - 1].is_none()
            && accessors[i - 1].last_token().is_some_and(|t| t.kind == SyntaxKind::CloseBrace)
            && gap.trim().is_empty();
        if collapse {
            trim_trailing_whitespace(&mut text);
            text.push(' ');
        } else if after_block {
            text.push_str(&line_breaks(gap, 2, usize::MAX, nl));
            // The formatter's indentation (pinned).
            text.push_str(cx.line_indentation(first.range.start));
            pinned.push(text.len());
        } else {
            text.push_str(gap);
        }
        if all_bodiless && !after_block {
            pinned.push(text.len());
        }
        match conv {
            Some(t) => {
                text.push_str(t);
                pos = last.full_range().end;
            }
            None => {
                text.push_str(&cx.src[first.range.start..last.range.end]);
                pos = last.range.end;
            }
        }
    }
    text.push_str(&cx.src[pos..close.range.start]);
    if all_bodiless {
        pinned.push(text.len());
    }
    Some(Fix {
        start: open.range.end,
        end: close.range.start,
        text,
        format_end: close.range.start,
        extra_format: Some((open.range.start, cx.next(close).map_or(cx.src.len(), |t| t.range.start))),
        pinned,
        // Wrapping is suppressed in the property: the gap before its `{` stays.
        pinned_original: if all_bodiless { vec![open.range.start] } else { Vec::new() },
        outdented: Vec::new(),
    })
}

/// The line breaks of a gap the fix lays out, `min` to `max` of them: the gap's own (LF stays
/// LF in a CRLF file), the first `max` of them, when it has at least `min`; else `min` new
/// ones with the formatter's newline.
fn line_breaks(gap: &str, min: usize, max: usize, nl: &str) -> String {
    if gap.chars().any(|c| !c.is_whitespace()) {
        return nl.repeat(min);
    }
    let mut found = Vec::new();
    let mut rest = gap;
    while let Some(i) = rest.find(['\n', '\r']) {
        let len = if rest[i..].starts_with("\r\n") { 2 } else { 1 };
        found.push(&rest[i..i + len]);
        rest = &rest[i + len..];
    }
    if found.len() >= min { found[..found.len().min(max)].concat() } else { nl.repeat(min) }
}

/// Writes `trivia` without the whitespace that ends a line; the cleanup that removes it
/// writes the line break after it with its own newline.
fn push_without_trailing_whitespace(text: &mut String, trivia: &[SyntaxTrivia], nl: &str) {
    let mut i = 0;
    while i < trivia.len() {
        let t = &trivia[i];
        if is_directive(t) && !text.ends_with(['\n', '\r']) {
            // A directive starts its line.
            text.push_str(nl);
        }
        if t.kind == SyntaxKind::Whitespace && trivia.get(i + 1).is_none_or(|n| n.kind == SyntaxKind::EndOfLine) {
            if i + 1 < trivia.len() {
                text.push_str(nl);
            }
            i += 2;
            continue;
        }
        text.push_str(&t.text);
        i += 1;
    }
}

/// `trivia` as written, but a directive starts its line and trailing whitespace at the end
/// (before the next member's leading trivia) is dropped.
fn push_keeping_line_ends(text: &mut String, trivia: &[SyntaxTrivia], nl: &str) {
    for (i, t) in trivia.iter().enumerate() {
        if is_directive(t) && !text.ends_with(['\n', '\r']) {
            text.push_str(nl);
        }
        if t.kind == SyntaxKind::Whitespace && i + 1 == trivia.len() {
            break;
        }
        text.push_str(&t.text);
    }
}

/// The whitespace a collapsed gap replaces: the trailing whitespace already written (the
/// trailing trivia of the previous changed accessor) and the gap itself.
fn text_tail_gap(text: &str, gap: &str) -> String {
    let tail = &text[text.trim_end_matches(|c: char| c.is_whitespace()).len()..];
    format!("{tail}{gap}")
}

/// The accessor's body ends with a comment (after its `;` or in its `}`).
fn ends_with_comment(accessor: &SyntaxNode) -> bool {
    let tokens: Vec<&SyntaxToken> = accessor.tokens().collect();
    let n = tokens.len();
    tokens[n.saturating_sub(2)..]
        .iter()
        .any(|t| t.trailing_trivia.iter().any(is_comment) || t.leading_trivia.iter().any(is_comment))
}

fn count_breaks(text: &str) -> usize {
    text.matches('\n').count() + text.matches('\r').count() - text.matches("\r\n").count()
}

fn trim_trailing_whitespace(text: &mut String) {
    let len = text.trim_end_matches(|c: char| c.is_whitespace()).len();
    text.truncate(len);
}

/// The gap between the new `}` of a member and `next`, the first token of the next member:
/// two line breaks, or, before a comment, one more line break than the trivia has (two
/// when no line break precedes the comment); before a directive, one line break and the
/// trivia as it is. `None` when `next` does not start a member.
fn gap_after_member_close(cx: &Cx<'_>, next: &SyntaxToken, member_indent: usize) -> Option<String> {
    if next.kind == SyntaxKind::Eof {
        return None;
    }
    let nl = cx.newline;
    let leading = &next.leading_trivia;
    // The container's `}`: its comments and directives keep their lines after one line
    // break; with nothing but whitespace, the `}` goes on the next line.
    if next.kind == SyntaxKind::CloseBrace {
        if leading.iter().any(|t| !is_ws_or_eol(t)) {
            return Some(format!("{nl}{}", trivia_text(leading)));
        }
        let indentation = cx.indentation(member_indent.saturating_sub(cx.unit()));
        return Some(format!("{nl}{indentation}"));
    }
    // A member that does not start its line gets the indentation of the members.
    let indentation = match leading.last() {
        Some(t) if t.kind == SyntaxKind::Whitespace && leading.iter().any(|t| t.kind == SyntaxKind::EndOfLine) => {
            t.text.clone()
        }
        _ if leading.iter().any(|t| t.kind == SyntaxKind::EndOfLine) => String::new(),
        _ => cx.indentation(member_indent),
    };
    match leading.iter().position(|t| !is_ws_or_eol(t)) {
        Some(first) if matches!(leading[first].kind, SyntaxKind::SingleLineComment | SyntaxKind::MultiLineComment | SyntaxKind::XmlDocComment) => {
            let before = leading[..first].iter().filter(|t| t.kind == SyntaxKind::EndOfLine).count();
            let added = if before < 1 { 2 } else { 1 };
            let mut gap = nl.repeat(before + added);
            // The comment's own indentation, then the rest as it is.
            if let Some(ws) = leading[..first].last().filter(|t| t.kind == SyntaxKind::Whitespace) {
                gap.push_str(&ws.text);
            } else {
                gap.push_str(&indentation);
            }
            // Line breaks after the comment keep their text (CRLF or LF).
            gap.push_str(&trivia_text(&leading[first..]));
            Some(gap)
        }
        // A directive keeps its lines: the `}` gets its own.
        Some(_) => Some(format!("{nl}{}", trivia_text(leading))),
        // The `;`'s line break goes before the new `}`: a blank line already there, with
        // nothing else, is left as written (an LF stays LF in a CRLF file).
        None if matches!(
            leading.iter().map(|t| t.kind).collect::<Vec<_>>()[..],
            [SyntaxKind::EndOfLine, SyntaxKind::EndOfLine] | [SyntaxKind::EndOfLine, SyntaxKind::EndOfLine, SyntaxKind::Whitespace]
        ) =>
        {
            Some(trivia_text(leading))
        }
        None => Some(format!("{nl}{nl}{indentation}")),
    }
}

/// The indentation (columns) of a declaration once formatted: its line's, or, when it
/// does not start its line, one level more than its container's line.
fn decl_indentation(cx: &Cx<'_>, node: &SyntaxNode, parents: &[&SyntaxNode]) -> usize {
    let Some(first) = node.first_token() else { return 0 };
    let starts_line = first.leading_trivia.iter().any(|t| t.kind == SyntaxKind::EndOfLine)
        || cx.previous(first).is_none_or(|p| p.trailing_trivia.iter().any(|t| t.kind == SyntaxKind::EndOfLine));
    if starts_line {
        return cx.columns(cx.line_indentation(first.range.start));
    }
    // The `{` of the type or block holding the declaration.
    let open = parents.iter().rev().find_map(|p| p.child_tokens().find(|t| t.kind == SyntaxKind::OpenBrace));
    match open {
        Some(open) => cx.columns(cx.line_indentation(open.range.start)) + cx.unit(),
        None => cx.columns(cx.line_indentation(first.range.start)),
    }
}

/// Copies `text`, moving the start of every line after the first by `shift` columns.
fn push_shifted(cx: &Cx<'_>, out: &mut String, text: &str, shift: usize) {
    if shift == 0 {
        out.push_str(text);
        return;
    }
    // A shifted line's gap is rebuilt by the cleanup: its line breaks (blank lines
    // included) take the configured newline.
    let mut rest = text;
    while let Some(p) = rest.find(['\n', '\r']) {
        out.push_str(&rest[..p]);
        rest = &rest[p..];
        let gap_len = rest.len() - rest.trim_start_matches([' ', '\t', '\n', '\r']).len();
        let gap = &rest[..gap_len];
        rest = &rest[gap_len..];
        let last_break = gap.rfind(['\n', '\r']).map_or(0, |q| q + 1);
        let ws = &gap[last_break..];
        if rest.is_empty() {
            out.push_str(gap);
        } else {
            out.push_str(&crate::code_style::normalize_line_endings(&gap[..last_break], cx.newline));
            out.push_str(&cx.indentation(cx.columns(ws) + shift));
        }
    }
    out.push_str(rest);
}

/// `CreateReturnStatementForExpression` of methods and local functions: `async` methods
/// return a value when their return type is generic (`Task<T>`), others when it is not
/// `void`. `None` when only the semantic model can tell (an `async` method whose
/// non-generic return type may be a using alias of a generic type).
fn returns_value(cx: &Cx<'_>, decl: &SyntaxNode) -> Option<bool> {
    // The return type: the children between the modifiers and the name (a token, or a
    // qualified name for an explicit interface implementation) before the parameters.
    let children = decl.children();
    let mut name_index = children
        .iter()
        .position(|c| c.as_node().is_some_and(|n| n.kind() == SyntaxKind::ParameterList))?;
    while name_index > 0
        && children[name_index - 1].as_node().is_some_and(|n| n.kind() == SyntaxKind::TypeParameterList)
    {
        name_index -= 1;
    }
    let name_index = name_index.checked_sub(1)?;
    let mut is_async = false;
    let mut type_parts: Vec<&csfmt_syntax::SyntaxElement> = Vec::new();
    for child in &children[..name_index] {
        if let Some(t) = child.as_token()
            && type_parts.is_empty()
        {
            if t.text == "async" {
                is_async = true;
                continue;
            }
            if matches!(
                t.text.as_str(),
                "public" | "private" | "protected" | "internal" | "static" | "virtual" | "override" | "abstract"
                    | "sealed" | "new" | "extern" | "unsafe" | "partial" | "readonly" | "file" | "required"
            ) {
                continue;
            }
        }
        if type_parts.is_empty() && child.as_node().is_some_and(|n| n.kind() == SyntaxKind::AttributeList) {
            continue;
        }
        type_parts.push(child);
    }
    let is_void = type_parts.first().and_then(|p| p.as_token()).is_some_and(|t| t.text == "void")
        && type_parts.get(1).and_then(|p| p.as_token()).is_none_or(|t| t.text != "*");
    if !is_async {
        return Some(!is_void);
    }
    // `async`: a value when the return type is generic (`Task<int>`, `ValueTask<T>?`).
    let is_generic = |parts: &[&csfmt_syntax::SyntaxElement]| {
        parts.iter().any(|p| match p.as_node() {
            Some(n) => n.kind() == SyntaxKind::GenericName || n.tokens().any(|t| t.text == "<"),
            None => p.as_token().is_some_and(|t| t.text == "<"),
        })
    };
    if is_generic(&type_parts) {
        return Some(true);
    }
    if is_void {
        return Some(false);
    }
    // A non-generic name may be a using alias of a generic type.
    let name = type_parts.iter().rev().find_map(|p| p.as_token().filter(|t| t.kind == SyntaxKind::Identifier))?;
    Some(alias_is_generic(cx, &name.text))
}

/// `using name = target;` in the document names a generic type.
fn alias_is_generic(cx: &Cx<'_>, name: &str) -> bool {
    let tokens = &cx.tokens;
    for i in 0..tokens.len().saturating_sub(2) {
        if tokens[i].text == "using" && tokens[i + 1].text == name && tokens[i + 2].text == "=" {
            return tokens[i + 3..].iter().take_while(|t| t.text != ";").any(|t| t.text == "<");
        }
    }
    false
}

// =============================================================================
// Lambdas (IDE0053)
// =============================================================================

/// One replacement of the source in the lambda pass: `[start, end)` becomes `text`.
struct LambdaEdit {
    start: usize,
    end: usize,
    text: String,
    /// Offsets in `text` of the tokens whose gap before them the cleanup keeps as written.
    kept: Vec<usize>,
}

/// IDE0053 over the document: `UseExpressionBodyForLambdaCodeFixProvider` replaces each
/// reported lambda with `UseExpressionBodyForLambdaCodeActionHelpers.Update`, annotated with
/// `Formatter.Annotation`: the cleanup formats the whole lambda. Nested lambdas are fixed
/// too (the fix-all forks the document per lambda), so a lambda's edits leave its body's
/// tokens alone and the edits of the lambdas inside it fall between them.
fn run_lambda_pass(source: &str, root: &SyntaxNode, options: &FormatOptions, pref: ExpressionBodyPreference) -> Option<String> {
    let cx = Cx::new(source, root, options);
    let generated = Generated::new(source, root);
    let mut edits: Vec<LambdaEdit> = Vec::new();
    // The lambdas, from their first token to the end of their last token's trailing trivia.
    let mut formatted: Vec<(usize, usize)> = Vec::new();
    let mut parents: Vec<&SyntaxNode> = Vec::new();
    visit(root, &mut parents, &mut |node, _| {
        if node.kind() != SyntaxKind::LambdaExpression {
            return;
        }
        if generated.as_ref().is_some_and(|g| g.covers(node)) {
            return;
        }
        let fix = if pref == ExpressionBodyPreference::False {
            lambda_to_block(&cx, node)
        } else {
            lambda_to_expression(&cx, node, pref)
        };
        let Some(fix) = fix else { return };
        let (Some(first), Some(last)) = (node.first_token(), node.last_token()) else { return };
        formatted.push((first.range.start, last.full_range().end));
        edits.extend(fix);
    });
    if edits.is_empty() {
        return Some(source.to_string());
    }
    edits.sort_by_key(|e| e.start);
    if edits.windows(2).any(|w| w[0].end > w[1].start) {
        return None;
    }

    let mut after = String::with_capacity(source.len() + 256);
    let mut pos = 0;
    let mut map: Vec<(usize, isize)> = Vec::new();
    let mut delta: isize = 0;
    let mut kept = Vec::new();
    for e in &edits {
        after.push_str(&source[pos..e.start]);
        kept.extend(e.kept.iter().map(|&k| after.len() + k));
        after.push_str(&e.text);
        pos = e.end;
        delta += e.text.len() as isize - (e.end - e.start) as isize;
        map.push((e.end, delta));
    }
    after.push_str(&source[pos..]);
    let to_after = |p: usize| -> usize {
        let d = map.iter().take_while(|&&(end, _)| end <= p).last().map_or(0, |&(_, d)| d);
        (p as isize + d) as usize
    };
    let ranges: Vec<(usize, usize)> = formatted.iter().map(|&(s, e)| (to_after(s), to_after(e))).collect();
    Some(format_fix_keeping(&after, options, &ranges, &[], &kept, &[]))
}

/// The `=>` of a lambda (anonymous methods have none) and its body.
fn lambda_parts(node: &SyntaxNode) -> Option<(&SyntaxToken, &csfmt_syntax::SyntaxElement)> {
    let children = node.children();
    let arrow = children.iter().position(|c| c.as_token().is_some_and(|t| t.text == "=>"))?;
    let body = children.get(arrow + 1)?;
    (arrow + 2 == children.len()).then_some((children[arrow].as_token()?, body))
}

/// `WithExpressionBody`: a block of one `return expr;` or `throw expr;` becomes `expr`
/// (`TryConvertToExpressionBody`). The `;`, the braces and their trivia go; the `=>` gets
/// `ElasticSpace` as its trailing trivia when it and the expression's leading trivia are only
/// whitespace.
///
/// A block lambda always targets a delegate, and its inferred return type is the
/// expression's, so `SpeculationAnalyzer` never objects to these. A block of one expression
/// statement is left: whether `X(() => { F(); })` may become `X(() => F())` is
/// `SpeculationAnalyzer`'s call (an overload taking a value-returning delegate would be
/// picked), which needs the semantic model.
fn lambda_to_expression(cx: &Cx<'_>, node: &SyntaxNode, pref: ExpressionBodyPreference) -> Option<Vec<LambdaEdit>> {
    let (arrow, body) = lambda_parts(node)?;
    let block = body.as_node().filter(|n| n.kind() == SyntaxKind::Block)?;
    let be = body_expression(cx, block)?;
    if be.statement.kind() == SyntaxKind::ExpressionStatement {
        return None;
    }
    let close = block.last_token()?;
    if pref == ExpressionBodyPreference::WhenOnSingleLine && !on_single_line(cx, be.first, be.last) {
        return None;
    }
    // `HasAcceptableDirectiveShape` and the lambda helper's check of the `;` (which takes
    // the `}`'s directives): any `#if` chain ends before the `}`, so a lambda with
    // directives around its statement is not converted. (`#pragma` / `#region` before a
    // `return` would move to the expression: left, as rare.)
    let statement_leading = &be.statement.first_token()?.leading_trivia;
    if statement_leading.iter().any(is_directive) || close.leading_trivia.iter().any(is_directive) {
        return None;
    }
    let leading = be.leading();
    let gap = if arrow.trailing_trivia.iter().all(is_ws_or_eol) && leading.iter().all(is_ws_or_eol) {
        format!("{} ", crate::code_style::ELASTIC_TRAILING)
    } else {
        let mut gap = trivia_text(&arrow.trailing_trivia);
        gap.push_str(&trivia_text(leading));
        gap
    };
    Some(vec![
        LambdaEdit { start: arrow.range.end, end: be.first.range.start, text: gap, kept: Vec::new() },
        LambdaEdit { start: be.last.full_range().end, end: close.full_range().end, text: String::new(), kept: Vec::new() },
    ])
}

/// `WithBlockBody` for `=> throw expr`: `Block(OpenBraceToken` + `ElasticCarriageReturnLineFeed,
/// throw expr;, CloseBraceToken)`. Only throw expressions are converted: any other body
/// becomes `return expr;` or `expr;` by the delegate's return type, and an expression tree's
/// lambda is not reported at all.
///
/// The cleanup lays the new braces out from the rules alone: they align with the first token
/// on the line where the lambda starts (`AddAlignmentBlockOperationRelativeToFirstTokenOnBaseTokenLine`),
/// the `{` on its own line when `csharp_new_line_before_open_brace` covers lambdas, the
/// statement one level deeper. csfmt's formatter lays out the whole document instead (an
/// object initializer the lambda is in would move to its own lines), so the fix writes these
/// gaps and the cleanup keeps them.
fn lambda_to_block(cx: &Cx<'_>, node: &SyntaxNode) -> Option<Vec<LambdaEdit>> {
    if !cx.options.language_at_least(70) {
        return None;
    }
    let (arrow, body) = lambda_parts(node)?;
    let throw = body.as_node().filter(|n| n.kind() == SyntaxKind::ThrowExpression)?;
    let first = throw.first_token()?;
    let last = throw.last_token()?;
    // `TryConvertToStatement`: not with directives before the expression. Comments before
    // the `throw` would be laid out by the formatter: left (rare).
    if !first.leading_trivia.iter().all(is_ws_or_eol) {
        return None;
    }
    let base = cx.columns(cx.line_indentation(node.first_token()?.range.start));
    let indent = cx.indentation(base);
    let inner = cx.indentation(base + cx.unit());
    let nl = cx.newline;
    let mut text = String::new();
    let mut kept = Vec::new();
    // The `=>`'s comments stay; its whitespace is formatted away.
    if let Some(last_comment) = arrow.trailing_trivia.iter().rposition(is_comment) {
        text.push_str(&trivia_text(&arrow.trailing_trivia[..=last_comment]));
    }
    if cx.options.new_line_before_open_brace.lambdas {
        text.push_str(nl);
        text.push_str(&indent);
    } else {
        text.push(' ');
    }
    kept.push(text.len());
    text.push('{');
    // `{` + `ElasticCarriageReturnLineFeed`, then the `throw`'s own leading trivia: when that
    // is the right indentation, the formatter leaves the gap as it is, with its hard `\r\n`.
    let leading = trivia_text(&first.leading_trivia);
    if !leading.is_empty() && leading == inner {
        text.push_str("\r\n");
    } else {
        text.push_str(nl);
    }
    text.push_str(&inner);
    kept.push(text.len());
    text.push_str(&cx.src[first.range.start..last.range.end]);
    text.push_str(&trivia_text(&last.trailing_trivia));
    text.push_str(&new_token(";"));
    text.push_str(nl);
    text.push_str(&indent);
    kept.push(text.len());
    text.push_str(&new_token("}"));
    // The marks sit before the tokens: the kept offsets point at the marks' tokens.
    Some(vec![LambdaEdit { start: arrow.range.end, end: last.full_range().end, text, kept }])
}
