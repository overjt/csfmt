//! IDE0011 (`csharp_prefer_braces`): Roslyn's `CSharpAddBracesDiagnosticAnalyzer` and
//! `CSharpAddBracesCodeFixProvider`.
//!
//! The analyzer reports an `if`, `else`, `for`, `foreach`, `while`, `do`, `using`, `lock` or
//! `fixed` whose embedded statement is not a block, except an `else if`, a `using` / `lock` /
//! `fixed` directly in one of the same kind (a stack), one with a conditional or region
//! directive whose matching directive is outside it, and, for `when_multiline`, one that is
//! not "multi-line" (`IsConsideredMultiLine`) unless another part of its `if` / `else`
//! chain has braces (`RequiresBracesToMatchContext`).
//!
//! The fix-all replaces each reported embedded statement with `SyntaxFactory.Block(...)`,
//! nested ones included, so every statement is analyzed on the original tree. The new
//! braces carry elastic trivia: the cleanup puts them on their own lines, unless one of
//! Roslyn's suppress-wrapping operations holds the gap (a statement, member, lambda, ...
//! written on one line, a collection initializer). Such a gap becomes a single space, even
//! when it had a line break.

use csfmt_config::{FormatOptions, PreferBraces};
use csfmt_syntax::{SyntaxKind, SyntaxToken, SyntaxTrivia, TextRange};

use crate::TextEdit;
use crate::code_style::new_token;
use crate::cst::{CstIndex, apply_edits, overlaps_any_error, target_eol};

/// Adds the braces IDE0011 asks for. Returns the new text with elastic marks around the new
/// braces ([`crate::code_style::format_fix`]), but in the gaps where Roslyn suppresses
/// wrapping: their whitespace is final. Also returns the `pinned` offsets of that text: the
/// gaps next to a new brace whose line breaks are already the ones the cleanup gives them.
///
/// The new `{` goes before the embedded statement's leading trivia, as `Block(statement)`
/// does, so a comment line before the statement moves into the block, and wrapping
/// suppression applies.
pub(crate) fn add_braces(source: &str, options: &FormatOptions) -> (String, Vec<usize>) {
    if options.prefer_braces == PreferBraces::False
        || options.is_rule_disabled("IDE0011", Some("csharp_prefer_braces"))
    {
        return (source.to_string(), Vec::new());
    }

    let parse = crate::parse_source(source, options);
    let errors = parse.errors();
    let cst = CstIndex::build(parse.syntax());
    let directives = DirectiveGroups::build(&cst);

    // `dotnet format style` fixes the document of each target framework's project from the
    // same text and merges the changes. csfmt fixes the targets one after the other: a
    // statement that is also active under a target fixed before was analyzed there, on the
    // text before any new braces.
    let fixed_before: Vec<Vec<(usize, usize)>> = options
        .fixed_target_symbols
        .iter()
        .map(|symbols| {
            let mut other = options.clone();
            other.preprocessor_symbols = Some(symbols.clone());
            let parse = crate::parse_source(source, &other);
            let other_cst = CstIndex::build(parse.syntax());
            let mut active: Vec<(usize, usize)> =
                other_cst.tokens.iter().map(|t| (t.token.range.start, t.token.range.end)).collect();
            active.sort_unstable();
            active
        })
        .collect();

    // The embedded statement of every reported statement.
    let mut targets: Vec<usize> = Vec::new();
    for node_id in 0..cst.nodes.len() {
        let Some(body_id) = add_braces_target(source, &cst, &directives, node_id, options) else {
            continue;
        };
        let body = &cst.nodes[body_id];
        if crate::style::in_generated_code_declaration(&cst, node_id)
            || cst.nodes[node_id].in_preprocessor_token_tree
            || overlaps_any_error(cst.nodes[node_id].node.trimmed_range(), errors)
            || body.node.descendants().any(|d| d.kind() == SyntaxKind::Error)
            || body.first_tok == 0
            || body.first_tok >= body.last_tok
            || body.last_tok > cst.tokens.len()
        {
            continue;
        }
        let first = cst.tokens[body.first_tok].token.range;
        if fixed_before.iter().any(|active| active.binary_search(&(first.start, first.end)).is_ok()) {
            continue;
        }
        targets.push(body_id);
    }
    if targets.is_empty() {
        return (source.to_string(), Vec::new());
    }

    // Gaps (by the index of the token after them) that get new braces.
    let mut opens: Vec<usize> = targets.iter().map(|&b| cst.nodes[b].first_tok).collect();
    let mut closes: Vec<usize> = targets.iter().map(|&b| cst.nodes[b].last_tok).collect();
    opens.sort_unstable();
    closes.sort_unstable();
    let elastic = |gap: usize| opens.binary_search(&gap).is_ok() || closes.binary_search(&gap).is_ok();
    // An operation that starts before an embedded statement and ends at its last token ends
    // at the new `}` in the fixed tree.
    let ends_at_new_brace = |first: usize, last: usize| {
        targets.iter().any(|&b| first < cst.nodes[b].first_tok && last + 1 == cst.nodes[b].last_tok)
    };
    let suppressed =
        |gap: usize| wrapping_suppressed(&cst, options, gap, &elastic, &ends_at_new_brace);

    let eol = target_eol(source, options);
    let close = format!("{eol}{}", new_token("}"));
    let mut gaps: Vec<usize> = opens.iter().chain(&closes).copied().collect();
    gaps.sort_unstable();
    gaps.dedup();
    let mut edits: Vec<TextEdit> = Vec::new();
    // The pinned gaps: the index of an edit (they go in document order) and an offset in its
    // text before the token that ends the gap.
    let mut pins: Vec<(usize, usize)> = Vec::new();
    for gap in gaps {
        let n_open = opens.iter().filter(|&&g| g == gap).count();
        let n_close = closes.iter().filter(|&&g| g == gap).count();
        let prev = cst.tokens[gap - 1].token;
        // The statement ends the file (a top-level statement): the new `}` goes after the
        // trailing trivia of its last token, so its line break comes before the `}` and the
        // file ends with it, but for comments after it.
        let Some(next) = cst.tokens.get(gap).map(|t| t.token) else {
            let pos = prev.full_range().end;
            let ends_line = prev.trailing_trivia.last().is_some_and(|t| t.kind == SyntaxKind::EndOfLine);
            let mut replacement = close.repeat(n_close);
            if ends_line {
                replacement.drain(..eol.len());
            }
            // A comment or directive after it starts the next line (the new `}` carries an
            // elastic line break); blank lines after it go.
            let end = if source[pos..].trim().is_empty() {
                source.len()
            } else {
                replacement.push_str(eol);
                pos
            };
            edits.push(TextEdit { range: TextRange::new(pos, end), replacement });
            continue;
        };
        if suppressed(gap) && let Some(text) = one_line_gap(prev, next, n_open, n_close) {
            let range = TextRange::new(prev.range.end, next.range.start);
            edits.push(TextEdit { range, replacement: text });
            continue;
        }
        if n_close > 0
            && n_open == 0
            && let Some(after) = gap_after_close(&cst, options, gap)
        {
            let start = trailing_inline_end(prev);
            let mut replacement = close.repeat(n_close);
            if let Some(line_end) = line_end_after(prev) {
                // The gap before the (first) `}` is the statement's own line break.
                replacement.replace_range(..eol.len(), line_end);
                pins.push((edits.len(), line_end.len()));
            }
            replacement.push_str(&after);
            pins.push((edits.len(), replacement.len()));
            edits.push(TextEdit { range: TextRange::new(start, next.range.start), replacement });
            continue;
        }
        if n_close > 0 {
            let pos = trailing_inline_end(prev);
            edits.push(TextEdit { range: TextRange::new(pos, pos), replacement: close.repeat(n_close) });
        }
        if n_open > 0 {
            let (edit, edit_pins) = open_brace_edit(&cst, options, gap, eol);
            pins.extend(edit_pins.into_iter().map(|p| (edits.len(), p)));
            edits.push(edit);
        }
    }

    let mut pinned = Vec::new();
    let mut delta: isize = 0;
    for (i, edit) in edits.iter().enumerate() {
        let start = (edit.range.start as isize + delta) as usize;
        pinned.extend(pins.iter().filter(|p| p.0 == i).map(|p| start + p.1));
        delta += edit.replacement.len() as isize - (edit.range.end - edit.range.start) as isize;
    }
    (apply_edits(source, edits), pinned)
}

/// The whitespace between a new `}` and token `gap`, with the line breaks the cleanup gives
/// it; `None` when it holds a comment or directive, or `else` goes on the line of the `}`.
///
/// `Block(statement)` leaves the statement's trailing trivia, with its line break, before the
/// `}`: the gap is the elastic trivia of the `}` and the next token's leading trivia.
/// - Before `else`, `NewLineUserSettingFormattingRule` asks for one line break with
///   `PreserveLines`: the blank lines stay.
/// - Elsewhere `ElasticTriviaFormattingRule` forces the count of `LineBreaksAfterCloseBrace`
///   (`ForceLines`): one before `}` and the `while` of a `do`, else two, however many
///   there were.
///
/// A gap that already has them keeps its text, line endings included.
fn gap_after_close(cst: &CstIndex<'_>, options: &FormatOptions, gap: usize) -> Option<String> {
    let next = cst.tokens[gap].token;
    let whitespace = |t: &SyntaxTrivia| matches!(t.kind, SyntaxKind::Whitespace | SyntaxKind::EndOfLine);
    if !next.leading_trivia.iter().all(whitespace) {
        return None;
    }
    let breaks = next.leading_trivia.iter().filter(|t| t.kind == SyntaxKind::EndOfLine).count();
    let wanted = match next.text.as_str() {
        "else" if !options.new_line_before_else => return None,
        "else" => breaks.max(1),
        "}" => 1,
        "while" if cst.nodes[cst.tokens[gap].parent].kind == SyntaxKind::DoStatement => 1,
        _ => 2,
    };
    if breaks == wanted && !has_blank_line_whitespace(&next.leading_trivia) {
        return Some(next.leading_trivia.iter().map(|t| t.text.as_str()).collect());
    }
    // The next token's own indentation: the formatter moves what follows by its change.
    let indentation = next.leading_trivia.last().filter(|t| t.kind == SyntaxKind::Whitespace);
    let line_breaks = crate::code_style::fallback_newline(options).repeat(wanted);
    Some(line_breaks + indentation.map_or("", |t| t.text.as_str()))
}

/// Whitespace at the end of a line of `trivia`: the formatter removes it, rewriting the gap.
fn has_blank_line_whitespace(trivia: &[SyntaxTrivia]) -> bool {
    trivia.windows(2).any(|w| w[0].kind == SyntaxKind::Whitespace && w[1].kind == SyntaxKind::EndOfLine)
}

/// The line break that ends the line of `tok`, when only a comment may stand between them
/// and no whitespace ends the line.
fn line_end_after(tok: &SyntaxToken) -> Option<&str> {
    let last = tok.trailing_trivia.last().filter(|t| t.kind == SyntaxKind::EndOfLine)?;
    (!has_blank_line_whitespace(&tok.trailing_trivia)).then_some(last.text.as_str())
}

/// The text of a gap where wrapping is suppressed: its comments and the new braces, separated
/// by single spaces. `None` when the gap holds a line comment or a directive (which need a
/// line break).
fn one_line_gap(prev: &SyntaxToken, next: &SyntaxToken, n_open: usize, n_close: usize) -> Option<String> {
    let mut text = String::new();
    let push_comments = |trivia: &[SyntaxTrivia], text: &mut String| -> Option<()> {
        for t in trivia {
            match t.kind {
                SyntaxKind::Whitespace | SyntaxKind::EndOfLine => {}
                SyntaxKind::MultiLineComment => {
                    text.push(' ');
                    text.push_str(&t.text);
                }
                _ => return None,
            }
        }
        Some(())
    };
    push_comments(&prev.trailing_trivia, &mut text)?;
    text.push_str(&" }".repeat(n_close));
    text.push_str(&" {".repeat(n_open));
    push_comments(&next.leading_trivia, &mut text)?;
    text.push(' ');
    Some(text)
}

/// The edit that puts a new `{` before token `gap` (the embedded statement's first token).
///
/// With no line break before a control block's `{`
/// (`csharp_new_line_before_open_brace` without `control_blocks`), the `{` goes at the end of
/// the previous token's line (the elastic gap gets a space), unless a line comment ends it.
///
/// Also returns the offsets, in the edit's text, of the pinned gaps ([`add_braces`]).
fn open_brace_edit(
    cst: &CstIndex<'_>,
    options: &FormatOptions,
    gap: usize,
    eol: &str,
) -> (TextEdit, Vec<usize>) {
    let prev_tok = cst.tokens[gap - 1].token;
    let first_tok = cst.tokens[gap].token;
    let open_pos = first_tok.range.start;
    let same_line = cst.tokens_on_same_line(gap - 1, gap);
    let comment_between = cst.has_comment_or_directive_between(gap - 1, gap);
    // (`for (;;)`: `SpacingFormattingRule`'s empty-for branch forces a space only when the
    // `{` is on the line of the `)`; on the next line, it stays there.)
    let owner = cst.tokens[gap - 1].parent;
    let empty_for = cst.nodes[owner].kind == SyntaxKind::ForStatement
        && crate::spacing::is_empty_for_statement(cst, owner);
    let brace_on_own_line = options.new_line_before_open_brace.control_blocks
        || prev_tok.trailing_trivia.iter().any(|t| t.kind == SyntaxKind::SingleLineComment)
        || (empty_for && !same_line);
    let open = new_token("{");
    if same_line {
        let (start, text) = match (comment_between, brace_on_own_line) {
            (true, true) => (open_pos, format!("{eol}{open}{eol}")),
            (true, false) => (open_pos, format!("{open}{eol}")),
            (false, true) => (prev_tok.range.end, format!("{eol}{open}{eol}")),
            (false, false) => (prev_tok.range.end, format!(" {open}{eol}")),
        };
        return (TextEdit { range: TextRange::new(start, open_pos), replacement: text }, Vec::new());
    }
    // Before the leading trivia, less its blank lines: the gap after the new `{` is elastic,
    // and the formatter gives it one line break.
    let lead = &first_tok.leading_trivia;
    let start = if brace_on_own_line {
        lead.first().map_or(open_pos, |t| t.range.start)
    } else {
        trailing_inline_end(prev_tok)
    };
    let j = lead
        .iter()
        .position(|t| !matches!(t.kind, SyntaxKind::Whitespace | SyntaxKind::EndOfLine))
        .unwrap_or(lead.len());
    let line_start = match j.checked_sub(1).map(|i| &lead[i]) {
        Some(ws) if ws.kind == SyntaxKind::Whitespace => ws.range.start,
        _ => lead.get(j).map_or(open_pos, |t| t.range.start),
    };
    let mut pins = Vec::new();
    let mut text = String::new();
    if !brace_on_own_line {
        text.push(' ');
    } else if options.new_line_before_open_brace.control_blocks && line_end_after(prev_tok).is_some() {
        pins.push(0);
    }
    text.push_str(&open);
    // One line break before the statement (one blank line in the source): it stays.
    match lead.as_slice() {
        [line_end] | [line_end, SyntaxTrivia { kind: SyntaxKind::Whitespace, .. }]
            if line_end.kind == SyntaxKind::EndOfLine =>
        {
            text.push_str(&line_end.text);
            pins.push(text.len());
        }
        _ => text.push_str(eol),
    }
    (TextEdit { range: TextRange::new(start, line_start), replacement: text }, pins)
}

/// Whether the cleanup keeps the gap before token `gap` on one line: some suppress operation
/// of an enclosing node holds it, was on one line (or suppresses wrapping whatever the
/// layout), and has no elastic trivia at its edges (`ContainsElasticTrivia`: next to a new
/// brace) unless it ignores them (`IgnoreElasticWrapping`).
///
/// `elastic(g)`: the gap before token `g` gets a new brace; `ends_at_new_brace(first, last)`:
/// an operation over those tokens ends at a new `}` in the fixed tree.
fn wrapping_suppressed(
    cst: &CstIndex<'_>,
    options: &FormatOptions,
    gap: usize,
    elastic: &dyn Fn(usize) -> bool,
    ends_at_new_brace: &dyn Fn(usize, usize) -> bool,
) -> bool {
    let mut node = Some(cst.tokens[gap - 1].parent);
    while let Some(id) = node {
        for op in crate::wrapping::node_suppress_operations(cst, options, id) {
            if op.first >= gap || op.last < gap || op.last >= cst.tokens.len() {
                continue;
            }
            if !op.always && cst.has_line_break_between(op.first, op.last) {
                continue;
            }
            if !op.ignore_elastic
                && (elastic(op.first + 1) || elastic(op.last) || ends_at_new_brace(op.first, op.last))
            {
                continue;
            }
            return true;
        }
        node = cst.nodes[id].parent;
    }
    false
}

/// The end of `tok`'s trailing comments on its line (or of the token).
fn trailing_inline_end(tok: &SyntaxToken) -> usize {
    let mut end = tok.range.end;
    for trivia in &tok.trailing_trivia {
        match trivia.kind {
            SyntaxKind::EndOfLine => break,
            SyntaxKind::SingleLineComment | SyntaxKind::MultiLineComment | SyntaxKind::XmlDocComment => {
                end = trivia.range.end;
            }
            _ => {}
        }
    }
    end
}

/// The embedded statement of `node_id` when `CSharpAddBracesDiagnosticAnalyzer` reports it.
fn add_braces_target(
    source: &str,
    cst: &CstIndex<'_>,
    directives: &DirectiveGroups,
    node_id: usize,
    options: &FormatOptions,
) -> Option<usize> {
    let kind = cst.nodes[node_id].kind;
    let body_id = embedded_statement(cst, node_id)?;
    let body_kind = cst.nodes[body_id].kind;
    match body_kind {
        SyntaxKind::Block => return None,
        SyntaxKind::IfStatement if kind == SyntaxKind::ElseClause => return None,
        SyntaxKind::LockStatement | SyntaxKind::UsingStatement | SyntaxKind::FixedStatement
            if body_kind == kind =>
        {
            return None;
        }
        _ => {}
    }
    match options.prefer_braces {
        PreferBraces::False => return None,
        PreferBraces::True => {}
        PreferBraces::WhenMultiline => {
            if !is_considered_multiline(source, cst, node_id, body_id)
                && !requires_braces_to_match_context(cst, node_id)
            {
                return None;
            }
        }
    }
    // `ContainsInterleavedDirective`: an `if` with an `else` only checks up to the end of
    // its embedded statement (the `else` gets its own diagnostic).
    let start = cst.tokens[cst.nodes[node_id].first_tok].token.range.start;
    let end_tok = if kind == SyntaxKind::IfStatement && else_clause(cst, node_id).is_some() {
        cst.nodes[body_id].last_tok
    } else {
        cst.nodes[node_id].last_tok
    };
    let end = cst.tokens[end_tok - 1].token.range.end;
    if directives.interleaved(start, end) {
        return None;
    }
    Some(body_id)
}

/// `GetEmbeddedStatement()`: the statement a control-flow statement or `else` owns (its
/// last statement child).
fn embedded_statement(cst: &CstIndex<'_>, node_id: usize) -> Option<usize> {
    if !matches!(
        cst.nodes[node_id].kind,
        SyntaxKind::IfStatement
            | SyntaxKind::ElseClause
            | SyntaxKind::ForStatement
            | SyntaxKind::ForEachStatement
            | SyntaxKind::WhileStatement
            | SyntaxKind::DoStatement
            | SyntaxKind::UsingStatement
            | SyntaxKind::LockStatement
            | SyntaxKind::FixedStatement
    ) {
        return None;
    }
    cst.direct_child_nodes(node_id)
        .into_iter()
        .rfind(|&c| cst.nodes[c].kind.is_statement())
}

fn else_clause(cst: &CstIndex<'_>, if_id: usize) -> Option<usize> {
    cst.direct_child_nodes(if_id)
        .into_iter()
        .find(|&c| cst.nodes[c].kind == SyntaxKind::ElseClause)
}

/// `FormattingRangeHelper.AreTwoTokensOnSameLine`: no line break between the end of `a`
/// and the start of `b`.
fn tokens_on_same_line_at(source: &str, cst: &CstIndex<'_>, a: usize, b: usize) -> bool {
    if a == b {
        return true;
    }
    let from = cst.tokens[a].token.range.end;
    let to = cst.tokens[b].token.range.start;
    from >= to || !source[from..to].contains(['\r', '\n', '\u{85}', '\u{2028}', '\u{2029}'])
}

/// `IsConsideredMultiLine`: the part before the embedded statement, the embedded statement,
/// or the part after it (the `while (...);` of a `do`; not an `else`) spans lines.
fn is_considered_multiline(source: &str, cst: &CstIndex<'_>, node_id: usize, body_id: usize) -> bool {
    let same = |a: usize, b: usize| tokens_on_same_line_at(source, cst, a, b);
    let first = cst.nodes[node_id].first_tok;
    let last = cst.nodes[node_id].last_tok - 1;
    let body_first = cst.nodes[body_id].first_tok;
    let body_last = cst.nodes[body_id].last_tok - 1;
    if same(first, last) {
        return false;
    }
    if !same(first, body_first - 1) || !same(body_first, body_last) {
        return true;
    }
    last != body_last && cst.nodes[node_id].kind != SyntaxKind::IfStatement && !same(body_last + 1, last)
}

/// `RequiresBracesToMatchContext`: an `if` / `else` whose `if` / `else if` / `else`
/// sequence has a block as one of its embedded statements.
fn requires_braces_to_match_context(cst: &CstIndex<'_>, node_id: usize) -> bool {
    let mut if_id = match cst.nodes[node_id].kind {
        SyntaxKind::IfStatement => node_id,
        SyntaxKind::ElseClause => match cst.nodes[node_id].parent {
            Some(p) => p,
            None => return false,
        },
        _ => return false,
    };
    while let Some(else_id) = cst.nodes[if_id].parent.filter(|&p| cst.nodes[p].kind == SyntaxKind::ElseClause)
        && let Some(outer) = cst.nodes[else_id].parent
    {
        if_id = outer;
    }
    loop {
        if embedded_statement(cst, if_id).is_some_and(|s| cst.nodes[s].kind == SyntaxKind::Block) {
            return true;
        }
        let Some(else_stmt) = else_clause(cst, if_id).and_then(|e| embedded_statement(cst, e)) else {
            return false;
        };
        match cst.nodes[else_stmt].kind {
            SyntaxKind::Block => return true,
            SyntaxKind::IfStatement => if_id = else_stmt,
            _ => return false,
        }
    }
}

/// The conditional (`#if` ... `#endif`) and region directives of a file, with their
/// matching directives, for `ContainsInterleavedDirective`.
struct DirectiveGroups {
    /// Each directive's span and the index of its group in `groups`.
    directives: Vec<(usize, usize, usize)>,
    /// The spans of a group's directives.
    groups: Vec<Vec<(usize, usize)>>,
}

impl DirectiveGroups {
    fn build(cst: &CstIndex<'_>) -> Self {
        let mut directives = Vec::new();
        let mut groups: Vec<Vec<(usize, usize)>> = Vec::new();
        let mut conditional: Vec<usize> = Vec::new();
        let mut regions: Vec<usize> = Vec::new();
        let trivia = cst
            .tokens
            .iter()
            .flat_map(|t| t.token.leading_trivia.iter().chain(&t.token.trailing_trivia))
            .chain(cst.eof.into_iter().flat_map(|t| t.leading_trivia.iter()));
        for t in trivia.filter(|t| t.kind == SyntaxKind::PreprocessorDirective) {
            let name: String = t
                .text
                .trim_start()
                .trim_start_matches('#')
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_alphabetic())
                .collect();
            let span = (t.range.start, t.range.end);
            let group = match name.as_str() {
                "if" => {
                    groups.push(Vec::new());
                    conditional.push(groups.len() - 1);
                    groups.len() - 1
                }
                "elif" | "else" => match conditional.last() {
                    Some(&g) => g,
                    None => continue,
                },
                "endif" => match conditional.pop() {
                    Some(g) => g,
                    None => continue,
                },
                "region" => {
                    groups.push(Vec::new());
                    regions.push(groups.len() - 1);
                    groups.len() - 1
                }
                "endregion" => match regions.pop() {
                    Some(g) => g,
                    None => continue,
                },
                _ => continue,
            };
            groups[group].push(span);
            directives.push((span.0, span.1, group));
        }
        // An unmatched `#region` has no matching directive: it is never interleaved.
        for g in regions {
            groups[g].clear();
        }
        Self { directives, groups }
    }

    /// Whether a directive inside `start..end` has a matching directive outside it.
    fn interleaved(&self, start: usize, end: usize) -> bool {
        self.directives.iter().any(|&(s, e, g)| {
            start <= s && e <= end && self.groups[g].iter().any(|&(ms, me)| ms < start || me > end)
        })
    }
}
