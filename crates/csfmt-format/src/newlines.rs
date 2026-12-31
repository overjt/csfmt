//! Pass 2: Newline & wrapping rules over the CST (`csharp_new_line_*` and `csharp_preserve_*`).

use std::collections::BTreeMap;

use csfmt_config::{EndOfLine, FormatOptions, IndentStyle};
use csfmt_syntax::{SyntaxError, SyntaxKind, SyntaxToken, SyntaxTrivia, TextRange};

use crate::TextEdit;
use crate::wrapping::WrappingSuppression;
use crate::cst::{
    CstIndex, FrozenInitializers, MissingTokens, PatternBraces, SkippedTokens, apply_edits,
    overlaps_any_error, target_eol,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GapDirective {
    EnsureNewline,
    /// A line break one of Roslyn's line operations asks for (`AdjustNewLinesOperation` with
    /// one line), inserted unless one of Roslyn's suppress operations that was on one line
    /// holds the gap (`WrappingSuppression`), whatever the preserve options say.
    RoslynLineBreak,
    RemoveNewline,
}

/// Applies all C# newline and wrapping rules over an already-built `CstIndex`.
pub(crate) fn format_newlines_with_cst(
    source: &str,
    cst: &CstIndex<'_>,
    errors: &[SyntaxError],
    options: &FormatOptions,
) -> String {
    let eol = target_eol(source, options);
    // With either preserve option off, csfmt proposes every line break Roslyn's rules ask for
    // and lets Roslyn's suppress operations (`WrappingSuppression`) veto them.
    let exact = !options.preserve_single_line_blocks || !options.preserve_single_line_statements;

    // Map from `next_tok_idx` -> desired newline directive for the gap `(next_tok_idx - 1, next_tok_idx)`.
    // Using a map prevents duplicate/conflicting edits on the same token boundary.
    let mut directives: BTreeMap<usize, GapDirective> = BTreeMap::new();

    // Multi-line property patterns place `{` per `object_collection_array_initializers`
    // (Roslyn): on its own line when set, pulled up onto the pattern's line otherwise.
    // A pattern whose `}` is missing ends at the token before the missing `}` (Roslyn's
    // `{`/`}` suppress and line operations still apply: the brace pair is valid).
    let missing = MissingTokens::build(cst, errors);
    let pattern_braces = PatternBraces::build(cst, &missing);
    let pattern_roles = crate::patterns::PatternRoles::build(cst);
    let unclosed = pattern_braces
        .unclosed
        .iter()
        .map(|&(open, after)| (open, after - 1, false));
    // With `object_collection_array_initializers` off, the gap before a property pattern's
    // `{` gets no line operation from any rule (`NewLineUserSettingFormattingRule` answers
    // `null`, also over the `,` of a switch expression arm): `true` joins it, `false` keeps
    // its line breaks. Applied after every other rule.
    let mut pattern_open_gaps: Vec<(usize, bool)> = Vec::new();
    for (open_idx, close_idx, has_close) in pattern_braces
        .pairs
        .iter()
        .map(|&(open, close)| (open, close, true))
        .chain(unclosed)
    {
        if open_idx == 0 {
            continue;
        }
        // With the option off, `NewLineUserSettingFormattingRule` forces the space before a
        // pattern's `{` (`x is\n{ A: 1 }` joins), one-line or not.
        if !options
            .new_line_before_open_brace
            .object_collection_array_initializers
        {
            pattern_open_gaps.push((
                open_idx,
                can_pull_pattern_open_brace(cst, &pattern_roles, open_idx, close_idx, has_close),
            ));
        }
        if !cst.has_line_break_between(open_idx, close_idx) {
            continue;
        }
        if options
            .new_line_before_open_brace
            .object_collection_array_initializers
        {
            set_directive(&mut directives, open_idx, GapDirective::EnsureNewline);
        }
        if has_close && open_idx + 1 < close_idx {
            set_directive(&mut directives, open_idx + 1, GapDirective::EnsureNewline);
            set_directive(&mut directives, close_idx, GapDirective::EnsureNewline);
        } else if !has_close && open_idx < close_idx {
            set_directive(&mut directives, open_idx + 1, GapDirective::EnsureNewline);
        }
    }

    // `x is int[]\n    ? a : b`: the `ForceSpaces` of "no space between an array type and ?"
    // joins the lines, like those of ranges and indexes (`a..\n b`, `^\n 1`).
    for j in 1..cst.tokens.len() {
        if (crate::spacing::question_after_array_type(cst, j)
            || range_or_index_gap(cst, j)
            || is_var_deconstruction_paren(cst, j))
            && !cst.is_in_error_node(j)
            && !missing.before(j)
        {
            set_directive(&mut directives, j, GapDirective::RemoveNewline);
        }
    }

    for node_id in 0..cst.nodes.len() {
        let kind = cst.nodes[node_id].kind;
        if kind == SyntaxKind::Error {
            continue;
        }

        // 1. Open/close brace newline rules (all 12 contexts + single-line block preservation).
        if let Some((open_idx, close_idx)) = cst.brace_pair(node_id) {
            handle_brace_container(cst, node_id, open_idx, Some(close_idx), options, exact, &mut directives);
        } else if let Some((open_idx, _)) = crate::indent::brace_pair_or_unclosed(cst, node_id) {
            // A `}` that is missing: the pair is still valid for Roslyn's brace rules, which
            // stop at the missing token.
            handle_brace_container(cst, node_id, open_idx, None, options, exact, &mut directives);
        }

        // 2. `else`, `catch`, `finally` newline rules.
        match kind {
            SyntaxKind::ElseClause => {
                let first = cst.nodes[node_id].first_tok;
                if first > 0 && first < cst.tokens.len() {
                    // `NewLineUserSettingFormattingRule`'s line operation, unless a suppress
                    // operation that was on one line holds the gap: the whole `if` statement
                    // (`if (a) F(); else G();`) or a construct around it, not the block
                    // before `else` alone (`if (a) { } else` then `{` breaks).
                    if options.new_line_before_else {
                        set_directive(&mut directives, first, clause_line_break(exact));
                    } else if cst.tokens[first - 1].token.kind == SyntaxKind::CloseBrace {
                        // `} else` joins only when the `}` is the if's own; the `}` of an
                        // embedded `for` body keeps (or gets) its line break.
                        let directive = if close_brace_belongs_to_if(cst, node_id) {
                            GapDirective::RemoveNewline
                        } else {
                            GapDirective::RoslynLineBreak
                        };
                        set_directive(&mut directives, first, directive);
                    }
                }
            }
            SyntaxKind::CatchClause => {
                let first = cst.nodes[node_id].first_tok;
                if first > 0 && first < cst.tokens.len() {
                    if options.new_line_before_catch {
                        set_directive(&mut directives, first, clause_line_break(exact));
                    } else if cst.tokens[first - 1].token.kind == SyntaxKind::CloseBrace {
                        set_directive(&mut directives, first, GapDirective::RemoveNewline);
                    }
                }
            }
            SyntaxKind::FinallyClause => {
                let first = cst.nodes[node_id].first_tok;
                if first > 0 && first < cst.tokens.len() {
                    if options.new_line_before_finally {
                        set_directive(&mut directives, first, clause_line_break(exact));
                    } else if cst.tokens[first - 1].token.kind == SyntaxKind::CloseBrace {
                        set_directive(&mut directives, first, GapDirective::RemoveNewline);
                    }
                }
            }
            _ => {}
        }

        // 2b. Roslyn's line operations (`TokenBasedFormattingRule`) that every mode applies
        // unless a suppress operation vetoes them.
        roslyn_line_operations(cst, node_id, &mut directives);

        // 2c. `} *`: the token after the `}` of a block, a type, an accessor list or a switch
        // statement goes on a new line.
        if let Some((_, close_idx)) = cst.brace_pair(node_id)
            && breaks_after_close_brace(cst, close_idx)
        {
            set_directive(&mut directives, close_idx + 1, GapDirective::RoslynLineBreak);
        }

        // 3. `csharp_preserve_single_line_statements = false`: split multiple statements on one line.
        if !options.preserve_single_line_statements {
            handle_single_line_statements(cst, node_id, options, &mut directives);
        }

        // 3b. Roslyn always puts consecutive `using` directives on separate lines.
        if matches!(
            kind,
            SyntaxKind::CompilationUnit
                | SyntaxKind::NamespaceDeclaration
                | SyntaxKind::FileScopedNamespaceDeclaration
        ) {
            let children = cst.direct_child_nodes(node_id);
            for window in children.windows(2) {
                if cst.nodes[window[0]].kind == SyntaxKind::UsingDirective
                    && cst.nodes[window[1]].kind == SyntaxKind::UsingDirective
                {
                    let next_tok = cst.nodes[window[1]].first_tok;
                    if next_tok > 0 && next_tok < cst.tokens.len() {
                        set_directive(&mut directives, next_tok, GapDirective::EnsureNewline);
                    }
                }
            }
        }

        // 4. `csharp_new_line_between_query_expression_clauses`.
        if kind == SyntaxKind::QueryExpression && options.new_line_between_query_expression_clauses
        {
            let info = &cst.nodes[node_id];
            let is_multiline = info.last_tok > info.first_tok
                && (cst.has_line_break_between(info.first_tok, info.last_tok - 1)
                    || cst.ends_with_missing_token_on_a_later_line(node_id));
            // Roslyn never splits a query written on one line (whatever
            // `csharp_preserve_single_line_statements` says).
            if is_multiline {
                for clause_id in cst.direct_child_nodes_iter(node_id).skip(1) {
                    if cst.nodes[clause_id].kind == SyntaxKind::QueryClause {
                        let first = cst.nodes[clause_id].first_tok;
                        if first > 0
                            && first < cst.tokens.len()
                            && !cst.tokens[first].token.is_keyword("into")
                        {
                            set_directive(&mut directives, first, GapDirective::EnsureNewline);
                        }
                    }
                }
            }
        }
    }

    for (open_idx, pull) in pattern_open_gaps {
        if pull {
            directives.insert(open_idx, GapDirective::RemoveNewline);
        } else {
            directives.remove(&open_idx);
        }
    }

    let frozen = FrozenInitializers::build(cst);
    let skipped = SkippedTokens::build(cst, source, errors);
    let declarations = crate::spacing::suppressed_declaration_gaps(cst, options, false);
    // With either preserve option off, follow Roslyn's suppress operations exactly: a gap
    // inside one that was on one line is never broken. `RoslynLineBreak` gaps always follow them.
    let suppression = (exact
        || directives.values().any(|&d| d == GapDirective::RoslynLineBreak))
    .then(|| WrappingSuppression::build(cst, options, &pattern_braces.pairs));
    let mut edits = Vec::new();
    let mut clause_shifts = Vec::new();
    for (&next_idx, &directive) in &directives {
        if next_idx == 0 || next_idx >= cst.tokens.len() {
            continue;
        }
        if frozen.freezes_gap_before(next_idx) {
            continue;
        }
        let prev_idx = next_idx - 1;
        if cst.is_in_error_node(prev_idx)
            || cst.is_in_error_node(next_idx)
            || missing.before(next_idx)
            || skipped.keeps_gap_before(next_idx)
            || skipped.keeps_gap_before(next_idx)
        {
            continue;
        }
        let prev_tok = cst.tokens[prev_idx].token;
        let next_tok = cst.tokens[next_idx].token;
        let gap_range = TextRange::new(prev_tok.range.end, next_tok.range.start);
        if overlaps_any_error(gap_range, errors) {
            continue;
        }

        match directive {
            GapDirective::EnsureNewline | GapDirective::RoslynLineBreak => {
                if (exact || directive == GapDirective::RoslynLineBreak)
                    && suppression.as_ref().is_some_and(|s| s.suppresses(next_idx))
                {
                    continue;
                }
                if cst.tokens_on_same_line(prev_idx, next_idx)
                    && let Some(mut edit) = make_insert_newline_edit(cst, source, prev_idx, next_idx, eol)
                {
                    // Roslyn puts a lambda block `{` moved to its own line under the start of
                    // the line where the lambda begins (`}, y =>\n{` keeps `{` under `}`).
                    // Give it that indentation now; the indentation pass keeps lambda braces
                    // where they are relative to their statement.
                    if let Some(indent) = lambda_brace_line_indent(cst, source, next_idx) {
                        // The `{` of an anonymous method (not of a lambda) also gets the
                        // `csharp_indent_braces` block of `IndentUserSettingsFormattingRule`:
                        // the line operation places it one level past that line. (A `{`
                        // already on its own line gets no line operation and stays.)
                        if options.indent_braces
                            && !crate::indent::is_lambda_body_block(cst, cst.tokens[next_idx].parent)
                        {
                            let cols = indent.chars().fold(0, |c, ch| {
                                let tab = options.tab_width.max(1);
                                if ch == '\t' { c - c % tab + tab } else { c + 1 }
                            });
                            let braces = crate::indent::render_indent(
                                cols + options.indent_size.max(1),
                                options,
                            );
                            edit.replacement = format!("{eol}{braces}");
                        } else {
                            edit.replacement = format!("{eol}{indent}");
                        }
                    }
                    edits.push(edit);
                }
            }
            GapDirective::RemoveNewline => {
                // Every join is a space operation in Roslyn (`AdjustSpacesOption.ForceSpaces`,
                // with no line operation for the pair), so
                // `ApplySpaceAndWrappingOperationsBody` skips it where spacing is suppressed.
                if !declarations[next_idx]
                    && !cst.tokens_on_same_line(prev_idx, next_idx)
                    && !cst.has_comment_or_directive_between(prev_idx, next_idx)
                {
                    edits.push(TextEdit {
                        range: gap_range,
                        replacement: " ".to_string(),
                    });
                    clause_shifts.extend(joined_clause_shift(cst, source, prev_idx, next_idx, options));
                }
            }
        }
    }
    apply_clause_shifts(cst, source, &frozen, &clause_shifts, &mut edits);

    // `dotnet_separate_import_directive_groups` is a formatting option in Roslyn: adjacent
    // using directives of different groups get a blank line between them (unless a comment
    // or directive sits between them).
    if options.separate_import_directive_groups {
        let mut usings: Vec<usize> = (0..cst.nodes.len())
            .filter(|&id| cst.nodes[id].kind == SyntaxKind::UsingDirective)
            .collect();
        usings.sort_by_key(|&id| cst.nodes[id].first_tok);
        // Roslyn separates nothing in a list whose groups are not contiguous
        // (`Bar`, `Foo`, `Bar.X`).
        let mut ungrouped_parents = std::collections::HashSet::new();
        let mut seen: Vec<(Option<usize>, (u8, String))> = Vec::new();
        for &id in &usings {
            let parent = cst.nodes[id].parent;
            let key = using_group(cst, id);
            let same_as_last = seen.last().is_some_and(|(p, k)| *p == parent && *k == key);
            if !same_as_last && seen.iter().any(|(p, k)| *p == parent && *k == key) {
                ungrouped_parents.insert(parent);
            }
            seen.push((parent, key));
        }
        for pair in usings.windows(2) {
            if ungrouped_parents.contains(&cst.nodes[pair[0]].parent) {
                continue;
            }
            let (a, b) = (&cst.nodes[pair[0]], &cst.nodes[pair[1]]);
            // `last_tok` is exclusive.
            if a.parent != b.parent || a.last_tok != b.first_tok {
                continue;
            }
            let (prev, next) = (a.last_tok - 1, b.first_tok);
            if cst.has_comment_or_directive_between(prev, next)
                || frozen.freezes_gap_before(next)
                || using_group(cst, pair[0]) == using_group(cst, pair[1])
            {
                continue;
            }
            let gap = TextRange::new(
                cst.tokens[prev].token.range.end,
                cst.tokens[next].token.range.start,
            );
            let line_breaks = source[gap.start..gap.end].matches('\n').count();
            if line_breaks == 1 {
                edits.push(TextEdit {
                    range: gap,
                    replacement: format!("{eol}{eol}"),
                });
            }
        }
    }

    // A block comment that starts a line does not keep a structural token (statement,
    // member, brace, `else`, attribute) on that line: Roslyn moves the token to the next line
    // (`/*note*/ F();` becomes `/*note*/` + `F();`).
    let gaps = if source.contains("/*") { cst.tokens.len() } else { 0 };
    for next_idx in 1..gaps {
        if frozen.freezes_gap_before(next_idx)
            || directives.get(&next_idx) == Some(&GapDirective::RemoveNewline)
            || cst.is_in_error_node(next_idx)
            || missing.before(next_idx)
            || skipped.keeps_gap_before(next_idx)
            || !starts_structural_line(cst, next_idx)
        {
            continue;
        }
        if let Some(comment_end) = block_comment_before_on_its_line(
            cst.tokens[next_idx - 1].token,
            cst.tokens[next_idx].token,
        ) {
            edits.push(TextEdit {
                range: TextRange::new(comment_end, cst.tokens[next_idx].token.range.start),
                replacement: eol.to_string(),
            });
        }
    }

    // The whitespace before a token that follows missing tokens gets no operation, but
    // Roslyn rewrites it when it cannot use it as it is, with one line break too many.
    for next_idx in 1..cst.tokens.len() {
        if missing.before(next_idx)
            && !cst.is_in_error_node(next_idx)
            && !skipped.keeps_gap_before(next_idx)
            && let Some(edit) = whitespace_after_missing_token(cst, next_idx, options, eol)
        {
            edits.push(edit);
        }
    }

    // Roslyn separates a file-scoped namespace from the code that directly follows it on
    // the next line with one blank line (not when a comment or directive comes first).
    for node_id in 0..cst.nodes.len() {
        if cst.nodes[node_id].kind != SyntaxKind::FileScopedNamespaceDeclaration {
            continue;
        }
        let Some(semi) = cst
            .direct_child_tokens_iter(node_id)
            .find(|&t| cst.tokens[t].token.kind == SyntaxKind::Semicolon)
        else {
            continue;
        };
        let next = semi + 1;
        if next >= cst.tokens.len()
            || cst.tokens[next].token.kind == SyntaxKind::Eof
            || cst.is_in_error_node(next)
            || missing.before(next)
            || skipped.keeps_gap_before(next)
            || cst.tokens_on_same_line(semi, next)
            || cst.has_comment_or_directive_between(semi, next)
            || directives.contains_key(&next)
        {
            continue;
        }
        let gap = TextRange::new(cst.tokens[semi].token.range.end, cst.tokens[next].token.range.start);
        let gap_text = &source[gap.start..gap.end];
        let line_breaks = gap_text.matches('\n').count()
            + gap_text.matches('\r').count()
            - gap_text.matches("\r\n").count();
        if line_breaks != 1 || overlaps_any_error(gap, errors) {
            continue;
        }
        let indent = gap_text
            .rsplit(['\n', '\r'])
            .next()
            .unwrap_or_default();
        edits.push(TextEdit {
            range: gap,
            replacement: format!("{eol}{eol}{indent}"),
        });
    }

    if !options.preserve_single_line_statements {
        // Written with Roslyn's `NewLine` (the platform newline without `end_of_line`).
        let newline = options
            .rewritten_whitespace_newline
            .filter(|_| options.end_of_line == EndOfLine::Preserve)
            .unwrap_or(eol);
        edits.extend(line_break_before_end_of_file(cst, source, newline));
    }

    apply_edits(source, edits)
}

/// `; <EOF>` with `csharp_preserve_single_line_statements = false`:
/// `NewLineUserSettingFormattingRule` asks for one line after the `;` of any statement but
/// a `for`, and it comes before `EndOfFileTokenFormattingRule` in the chain, so a top-level
/// statement that ends the file on its last line gets a line break after its `;` (before a
/// comment that follows it on that line: `M(); // c` becomes `M();` and ` // c`).
fn line_break_before_end_of_file(cst: &CstIndex<'_>, source: &str, eol: &str) -> Option<TextEdit> {
    let last = cst.tokens.len().checked_sub(1)?;
    let semi = cst.tokens[last].token;
    if semi.kind != SyntaxKind::Semicolon {
        return None;
    }
    let statement = cst.tokens[last].parent;
    if !cst.nodes[statement].kind.is_statement() || cst.nodes[statement].kind == SyntaxKind::ForStatement {
        return None;
    }
    // The token after the `;` is the end of file only when no `}` is missing after it: every
    // enclosing node is a statement (or `else` clause) without braces, up to the compilation
    // unit.
    let mut node = Some(statement);
    while let Some(id) = node {
        let k = cst.nodes[id].kind;
        let braceless = k == SyntaxKind::ElseClause || (k.is_statement() && k != SyntaxKind::Block);
        if k != SyntaxKind::CompilationUnit && (!braceless || cst.brace_pair(id).is_some()) {
            return None;
        }
        node = cst.nodes[id].parent;
    }
    let rest = &source[semi.range.end..];
    if rest.contains(['\n', '\r']) {
        return None;
    }
    let at = semi.range.end;
    Some(TextEdit {
        range: TextRange::new(at, at),
        replacement: eol.to_string(),
    })
}

/// The whitespace before token `idx` when the token before it is a zero-width missing token.
///
/// `TriviaDataFactory.Analyzer.Between` counts one line break more than the trivia of `idx`
/// holds when the last real token's trailing trivia ends with a line break (so that the token
/// is seen as starting a line). No operation touches a pair with a missing token, but when
/// `GetLineBreaksAndIndentation` cannot use the whitespace as it is (a tab with spaces
/// indentation, spaces worth a tab with tabs, whitespace before a line break), it becomes a
/// `ModifiedWhitespace`, which `ApplyTriviaOperations` writes out with all of those line
/// breaks: `a\n        F();` (missing `;` after `a`) gets a blank line with tabs.
fn whitespace_after_missing_token(
    cst: &CstIndex<'_>,
    idx: usize,
    options: &FormatOptions,
    eol: &str,
) -> Option<TextEdit> {
    let token = cst.tokens[idx].token;
    let leading = &token.leading_trivia;
    if leading.is_empty()
        || !leading
            .iter()
            .all(|t| matches!(t.kind, SyntaxKind::Whitespace | SyntaxKind::EndOfLine))
    {
        return None;
    }
    let previous_ends_line = cst.tokens[idx - 1]
        .token
        .trailing_trivia
        .last()
        .is_some_and(|t| t.kind == SyntaxKind::EndOfLine);
    let mut line_breaks = usize::from(previous_ends_line);
    let (mut spaces, mut tabs) = (0usize, 0usize);
    let (mut trailing_space, mut unknown) = (false, false);
    for trivia in leading {
        if trivia.kind == SyntaxKind::EndOfLine {
            trailing_space |= spaces > 0 || tabs > 0;
            line_breaks += 1;
            spaces = 0;
            tabs = 0;
            continue;
        }
        for c in trivia.text.chars() {
            match c {
                ' ' => spaces += 1,
                '\t' => tabs += 1,
                _ => unknown = true,
            }
        }
    }
    // Without a line break the token stays where it is (`GetSpaceOnSingleLine`).
    if line_breaks == 0 {
        return None;
    }
    let tab_width = options.tab_width.max(1);
    let as_is = !trailing_space
        && !unknown
        && match options.indent_style {
            IndentStyle::Space => tabs == 0,
            // `HasTabAfterSpace` only looks at earlier whitespace trivia of the line, never at
            // the one being read, so `  \t` passes.
            IndentStyle::Tab => spaces < tab_width,
        };
    if as_is {
        return None;
    }
    let indentation = tabs * tab_width + spaces;
    let start = leading[0].range.start;
    Some(TextEdit {
        range: TextRange::new(start, token.range.start),
        replacement: format!(
            "{}{}",
            eol.repeat(line_breaks),
            crate::indent::render_indent(indentation, options)
        ),
    })
}

fn set_directive(
    directives: &mut BTreeMap<usize, GapDirective>,
    tok_idx: usize,
    dir: GapDirective,
) {
    // EnsureNewline wins over RoslynLineBreak, which wins over RemoveNewline, when two rules
    // touch the same boundary.
    let rank = |d: GapDirective| match d {
        GapDirective::RemoveNewline => 0,
        GapDirective::RoslynLineBreak => 1,
        GapDirective::EnsureNewline => 2,
    };
    if directives.get(&tok_idx).is_none_or(|&old| rank(dir) >= rank(old)) {
        directives.insert(tok_idx, dir);
    }
}

/// Line breaks `TokenBasedFormattingRule.GetAdjustNewLinesOperation` and
/// `NewLineUserSettingFormattingRule` ask for around the tokens of `node_id`, as
/// `RoslynLineBreak` (applied unless a suppress operation that was on one line holds the gap).
fn roslyn_line_operations(
    cst: &CstIndex<'_>,
    node_id: usize,
    directives: &mut BTreeMap<usize, GapDirective>,
) {
    let node = &cst.nodes[node_id];
    let count = cst.tokens.len();
    match node.kind {
        // `: *` after a switch label, and `; case` / `{ case` / `} case` before one.
        SyntaxKind::SwitchSection => {
            for label in cst.direct_child_nodes_iter(node_id) {
                if cst.nodes[label].kind == SyntaxKind::SwitchLabel {
                    let first = cst.nodes[label].first_tok;
                    let after = cst.nodes[label].last_tok;
                    set_directive(directives, first, GapDirective::RoslynLineBreak);
                    // A block's `{` after the label follows `control_blocks` instead
                    // (`NewLineUserSettingFormattingRule` overrides this operation).
                    if after < node.last_tok && cst.tokens[after].token.kind != SyntaxKind::OpenBrace {
                        set_directive(directives, after, GapDirective::RoslynLineBreak);
                    }
                }
            }
        }
        // `, *` in a switch expression: each arm on its own line.
        SyntaxKind::SwitchExpression => {
            for comma in cst.direct_child_tokens_of_kind(node_id, SyntaxKind::Comma) {
                if comma + 1 < count && cst.tokens[comma + 1].token.kind != SyntaxKind::CloseBrace {
                    set_directive(directives, comma + 1, GapDirective::RoslynLineBreak);
                }
            }
        }
        // `] *` after the attribute list of a member, an accessor or the compilation unit
        // (`[A] [B] void M()` on several lines becomes one line per list).
        SyntaxKind::AttributeList => {
            let owner_is_member = node.parent.is_some_and(|p| {
                let kind = cst.nodes[p].kind;
                kind.is_member_declaration()
                    || matches!(
                        kind,
                        SyntaxKind::AccessorDeclaration | SyntaxKind::CompilationUnit
                    )
            });
            let after = node.last_tok;
            if owner_is_member
                && after > 0
                && after < count
                && cst.tokens[after - 1].token.kind == SyntaxKind::CloseBracket
            {
                set_directive(directives, after, GapDirective::RoslynLineBreak);
            }
        }
        // `; else` (the `}` of the if's own block is `NewLineUserSettingFormattingRule`'s).
        SyntaxKind::ElseClause => {
            let first = node.first_tok;
            if first > 0
                && first < count
                && cst.tokens[first - 1].token.kind == SyntaxKind::Semicolon
            {
                set_directive(directives, first, GapDirective::RoslynLineBreak);
            }
        }
        // `} ;`: an empty statement after the last token of a statement goes on its own line
        // (`ForceLinesIfOnSingleLine`). Not after `;`, which an earlier case of the rule
        // handles (`F(); ;` stays).
        SyntaxKind::EmptyStatement => {
            let first = node.first_tok;
            if first > 0
                && first < count
                && cst.tokens[first - 1].token.kind != SyntaxKind::Semicolon
                && is_last_token_of_statement(cst, first - 1)
            {
                set_directive(directives, first, GapDirective::RoslynLineBreak);
            }
        }
        _ => {}
    }
}

/// `TokenBasedFormattingRule`'s `} *` case: a line break after a `}` that does not close an
/// expression (`IsCloseBraceOfExpression`: an initializer, an anonymous type, a switch
/// expression, a property pattern), unless the next token continues the construct (`;`, the
/// `)` of an argument list or a statement header, an argument's `,`, `.`, a property's `=`).
/// The rules that come first in Roslyn's chain answer for `} else` / `catch` / `finally` /
/// `while` (`NewLineUserSettingFormattingRule`, the do-while case), for query clauses
/// (`QueryExpressionFormattingRule`) and for `{`, `}` and the end of file.
/// Whether `close_idx` is the `}` of a block, a type, a namespace, an accessor list or a
/// switch statement (not of an expression or a pattern: `!IsCloseBraceOfExpression`).
fn closes_block_like(cst: &CstIndex<'_>, close_idx: usize) -> bool {
    if cst.tokens[close_idx].token.kind != SyntaxKind::CloseBrace {
        return false;
    }
    let owner_kind = cst.nodes[cst.tokens[close_idx].parent].kind;
    matches!(
        owner_kind,
        SyntaxKind::Block
            | SyntaxKind::AccessorList
            | SyntaxKind::SwitchStatement
            | SyntaxKind::NamespaceDeclaration
            | SyntaxKind::ExtensionDeclaration
    ) || (owner_kind.is_type_declaration() && owner_kind != SyntaxKind::DelegateDeclaration)
}

pub(crate) fn breaks_after_close_brace(cst: &CstIndex<'_>, close_idx: usize) -> bool {
    let next_idx = close_idx + 1;
    if next_idx >= cst.tokens.len() || cst.tokens[close_idx].token.kind != SyntaxKind::CloseBrace {
        return false;
    }
    if !closes_block_like(cst, close_idx) {
        return false;
    }
    let next = cst.tokens[next_idx].token;
    let next_parent_kind = cst.nodes[cst.tokens[next_idx].parent].kind;
    match next.kind {
        SyntaxKind::OpenBrace
        | SyntaxKind::CloseBrace
        | SyntaxKind::Eof
        | SyntaxKind::Semicolon
        | SyntaxKind::Dot => false,
        // `IsParenInArgumentList`: both parentheses of an argument list (or `typeof(`,
        // `default(`, ...).
        SyntaxKind::OpenParen => !matches!(
            next_parent_kind,
            SyntaxKind::ArgumentList
                | SyntaxKind::TypeOfExpression
                | SyntaxKind::NameOfExpression
                | SyntaxKind::DefaultExpression
        ),
        // And `IsCloseParenOfParenthesizedExpression`, `IsCloseParenInStatement`.
        SyntaxKind::CloseParen => !matches!(
            next_parent_kind,
            SyntaxKind::ArgumentList
                | SyntaxKind::TypeOfExpression
                | SyntaxKind::NameOfExpression
                | SyntaxKind::DefaultExpression
                | SyntaxKind::ParenthesizedExpression
                | SyntaxKind::IfStatement
                | SyntaxKind::SwitchStatement
                | SyntaxKind::WhileStatement
                | SyntaxKind::DoStatement
                | SyntaxKind::ForStatement
                | SyntaxKind::ForEachStatement
                | SyntaxKind::LockStatement
                | SyntaxKind::UsingStatement
                | SyntaxKind::FixedStatement
        ),
        // The commas of initializers, argument lists, declarators, tuples and collection
        // expressions. Not those of switch expressions: the `IsCommaInSwitchExpression`
        // exception is not in the SDK's Roslyn, whose output breaks `}` (of a lambda or
        // anonymous method body) and the `,` that ends a switch expression arm.
        SyntaxKind::Comma => matches!(
            next_parent_kind,
            SyntaxKind::ForStatement
                | SyntaxKind::ParameterList
                | SyntaxKind::EnumDeclaration
                | SyntaxKind::SwitchExpression
        ),
        // `IsColonInCasePatternSwitchLabel`, `IsColonInSwitchExpressionArm`.
        SyntaxKind::Colon => !matches!(
            next_parent_kind,
            SyntaxKind::SwitchLabel | SyntaxKind::SwitchExpressionArm
        ),
        // `IsEqualsTokenInAutoPropertyInitializers`.
        SyntaxKind::Operator if next.text == "=" => {
            next_parent_kind != SyntaxKind::PropertyDeclaration
        }
        _ if next.is_keyword("else")
            || next.is_keyword("catch")
            || next.is_keyword("finally")
            || next.is_keyword("while") =>
        {
            false
        }
        _ if matches!(
            next.text.as_str(),
            "from" | "where" | "let" | "join" | "orderby" | "group" | "select"
        ) && next.kind.is_keyword()
            && in_query_expression(cst, next_idx) =>
        {
            false
        }
        _ => true,
    }
}

fn in_query_expression(cst: &CstIndex<'_>, tok_idx: usize) -> bool {
    let mut node = Some(cst.tokens[tok_idx].parent);
    while let Some(id) = node {
        if cst.nodes[id].kind == SyntaxKind::QueryExpression {
            return true;
        }
        node = cst.nodes[id].parent;
    }
    false
}

/// `IsLastTokenOfNode<StatementSyntax>`: whether the token is the last token of its innermost
/// enclosing statement.
fn is_last_token_of_statement(cst: &CstIndex<'_>, tok_idx: usize) -> bool {
    let mut node = Some(cst.tokens[tok_idx].parent);
    while let Some(id) = node {
        if cst.nodes[id].kind.is_statement() {
            return cst.nodes[id].last_tok == tok_idx + 1;
        }
        node = cst.nodes[id].parent;
    }
    false
}

/// Whether the `}` before an `else` closes a node that hangs directly off the `if` (its own
/// block, or a `switch`): Roslyn compares `}.Parent.Parent` with `else.Parent.Parent`.
pub(crate) fn close_brace_belongs_to_if(cst: &CstIndex<'_>, else_clause: usize) -> bool {
    let first = cst.nodes[else_clause].first_tok;
    let brace_owner = cst.tokens[first - 1].parent;
    cst.nodes[brace_owner].parent == cst.nodes[else_clause].parent
}

fn handle_brace_container(
    cst: &CstIndex<'_>,
    node_id: usize,
    open_idx: usize,
    close: Option<usize>,
    options: &FormatOptions,
    exact: bool,
    directives: &mut BTreeMap<usize, GapDirective>,
) {
    let closed = close.is_some();
    let close_idx = close.unwrap_or(cst.nodes[node_id].last_tok);
    let Some(want_newline) = brace_newline_setting(cst, node_id, options) else {
        return;
    };

    // Like Roslyn, a line break inside a token (a multi-line string) does not make the
    // block multi-line. Without `close` (`close_idx` is then the token after the node), the
    // missing `}` follows the trailing trivia of the node's last token.
    let is_single_line = if closed {
        !cst.has_line_break_between(open_idx, close_idx)
    } else {
        let last = close_idx - 1;
        !cst.has_line_break_between(open_idx, last) && !cst.tokens[last].token.has_trailing_newline()
    };
    let expand_initializer = should_expand_initializer_members(cst, node_id, options);

    // If this is an object or anonymous type initializer whose members should be on separate lines,
    // insert newlines after each comma between members (and around `{` / `}`).
    if expand_initializer {
        let commas = cst.direct_child_tokens_of_kind(node_id, SyntaxKind::Comma);
        for comma_idx in commas {
            let after_comma = comma_idx + 1;
            if after_comma < close_idx {
                set_directive(directives, after_comma, GapDirective::EnsureNewline);
            }
        }
    }

    // Preserve single-line blocks when configured (e.g., `public int X { get; set; }`,
    // `public void Foo() { }`, `new Foo { A = 1 }`). With
    // `csharp_preserve_single_line_statements = false` Roslyn still expands a one-line
    // `switch` statement.
    let kind = cst.nodes[node_id].kind;
    let preserve_single = is_single_line
        && options.preserve_single_line_blocks
        && !expand_initializer
        && (kind != SyntaxKind::SwitchStatement || options.preserve_single_line_statements);

    if preserve_single {
        // In exact mode, propose the `{` line break and let suppress operations decide.
        if exact
            && want_newline
            && open_idx > 0
            && !matches!(
                cst.tokens[open_idx - 1].token.kind,
                SyntaxKind::OpenParen | SyntaxKind::OpenBracket
            )
        {
            set_directive(directives, open_idx, GapDirective::EnsureNewline);
            return;
        }
        // With `csharp_preserve_single_line_statements = false`, a one-line block that follows
        // a control-flow header on the same line moves to its own line (`if (x)\n{ a(); }`)
        // while its contents stay on one line.
        if !options.preserve_single_line_statements
            && want_newline
            && kind == SyntaxKind::Block
            && open_idx > 0
            && cst.tokens_on_same_line(open_idx - 1, open_idx)
            && cst
                .parent_kind(node_id)
                .is_some_and(is_embedded_statement_parent)
        {
            set_directive(directives, open_idx, GapDirective::EnsureNewline);
            return;
        }
        // A one-line object initializer of a `new` expression that spans several lines moves
        // to its own line (`new X(\n    1)\n{ A = 1 }`), like Roslyn.
        if want_newline
            && kind == SyntaxKind::InitializerExpression
            && cst.parent_kind(node_id) == Some(SyntaxKind::ObjectCreationExpression)
            && is_object_initializer(cst, node_id)
            && let Some(parent) = cst.nodes[node_id].parent
            && cst.has_line_break_between(cst.nodes[parent].first_tok, open_idx)
        {
            set_directive(directives, open_idx, GapDirective::EnsureNewline);
            return;
        }
        // Otherwise Roslyn asks for the `{` line break too, and its suppress operations keep
        // the brace where it is when the construct was on one line (`expr\n    with { A = 1 }`
        // breaks, `x with { A = 1 }` does not).
        if want_newline
            && open_idx > 0
            && !matches!(
                cst.tokens[open_idx - 1].token.kind,
                SyntaxKind::OpenParen | SyntaxKind::OpenBracket
            )
        {
            set_directive(directives, open_idx, GapDirective::RoslynLineBreak);
            return;
        }
        // Still allow K&R (`want_newline == false`) to pull a next-line single-line block up if appropriate,
        // otherwise leave single-line blocks untouched.
        if !want_newline && open_idx > 0 && can_pull_open_brace_onto_prev_line(cst, open_idx) {
            set_directive(directives, open_idx, GapDirective::RemoveNewline);
        }
        return;
    }

    // Multi-line block (or `preserve_single_line_blocks == false` or expanded initializer).
    if open_idx > 0 {
        let prev_kind = cst.tokens[open_idx - 1].token.kind;
        if want_newline {
            // Don't force an extra newline if `{` is already preceded by `(` or `[`? Actually
            // for `Foo(new Bar { ... })`, prev token is `Bar`, not `(`. For nested `{ { 1 } }`,
            // prev token is `{`, so EnsureNewline puts inner `{` on its own line.
            if !matches!(prev_kind, SyntaxKind::OpenParen | SyntaxKind::OpenBracket) {
                set_directive(directives, open_idx, GapDirective::EnsureNewline);
            }
        } else if can_pull_open_brace_onto_prev_line(cst, open_idx) {
            set_directive(directives, open_idx, GapDirective::RemoveNewline);
        }
    }

    // Ensure non-empty multi-line blocks have newlines after `{` and before `}`.
    if !closed {
        if open_idx + 1 < close_idx {
            set_directive(directives, open_idx + 1, GapDirective::EnsureNewline);
        }
    } else if open_idx + 1 < close_idx {
        set_directive(directives, open_idx + 1, GapDirective::EnsureNewline);
        set_directive(directives, close_idx, GapDirective::EnsureNewline);
    } else if open_idx + 1 == close_idx
        && (kind == SyntaxKind::Block
            || !options.preserve_single_line_blocks
            || !options.preserve_single_line_statements)
    {
        // An empty block that is not preserved on one line becomes `{` / `}` on two lines.
        // With either preserve option off, Roslyn's suppress operations decide for every
        // kind of braces (`class D { }` is split, `new X { }` kept).
        set_directive(directives, close_idx, GapDirective::EnsureNewline);
    }
}

/// Evaluates `csharp_new_line_before_open_brace` across all 12 official Roslyn contexts.
pub(crate) fn brace_newline_setting(
    cst: &CstIndex<'_>,
    node_id: usize,
    options: &FormatOptions,
) -> Option<bool> {
    let flags = options.new_line_before_open_brace;
    let kind = cst.nodes[node_id].kind;
    let parent_kind = cst.parent_kind(node_id);

    match kind {
        // 1. types (including block-scoped namespaces and C# 14 extension blocks per Roslyn)
        SyntaxKind::ClassDeclaration
        | SyntaxKind::StructDeclaration
        | SyntaxKind::UnionDeclaration
        | SyntaxKind::RecordDeclaration
        | SyntaxKind::InterfaceDeclaration
        | SyntaxKind::EnumDeclaration
        | SyntaxKind::ExtensionDeclaration
        | SyntaxKind::NamespaceDeclaration => Some(flags.types),

        // 2. properties / events / indexers
        // Roslyn reads `properties` for properties, indexers and events alike: the `indexers` and
        // `events` values have no effect.
        SyntaxKind::AccessorList => Some(flags.properties),

        // 3. anonymous_types vs object_collection_array_initializers
        SyntaxKind::InitializerExpression => match parent_kind {
            Some(SyntaxKind::AnonymousObjectCreationExpression) => Some(flags.anonymous_types),
            Some(SyntaxKind::ObjectCreationExpression | SyntaxKind::WithExpression)
                if is_object_initializer(cst, node_id) =>
            {
                Some(flags.object_collection_array_initializers)
            }
            // Roslyn preserves `{` placement on multiline array & collection initializers
            // when `object_collection_array_initializers = true` (e.g. `new[] {`, `new Dict { { "k", v } }`).
            _ => {
                if flags.object_collection_array_initializers {
                    None
                } else {
                    Some(false)
                }
            }
        },

        // 4. switch statement (`control_blocks`) & switch expression. Roslyn governs the
        //    switch expression brace with `object_collection_array_initializers`.
        SyntaxKind::SwitchStatement => Some(flags.control_blocks),
        //    A switch expression that is a lambda's body is in the lambda context first
        //    (`{`'s grandparent is the lambda): `lambdas` gives the line operation
        //    (`ForceLinesIfOnSingleLine`, a no-op when the `{` already starts a line), and
        //    then the switch expression's space operation joins the lines unless
        //    `object_collection_array_initializers` is set.
        SyntaxKind::SwitchExpression => {
            if parent_kind == Some(SyntaxKind::LambdaExpression)
                && cst.nodes[node_id].parent.is_some_and(|lambda| {
                    !cst.direct_child_tokens_iter(lambda)
                        .any(|t| cst.tokens[t].token.is_keyword("delegate"))
                })
            {
                let on_previous_line = cst
                    .brace_pair(node_id)
                    .is_some_and(|(open, _)| open > 0 && cst.tokens_on_same_line(open - 1, open));
                Some(flags.lambdas && (flags.object_collection_array_initializers || on_previous_line))
            } else {
                Some(flags.object_collection_array_initializers)
            }
        }

        // 5. Block: disambiguate by parent node
        SyntaxKind::Block => match parent_kind {
            Some(
                SyntaxKind::MethodDeclaration
                | SyntaxKind::ConstructorDeclaration
                | SyntaxKind::DestructorDeclaration
                | SyntaxKind::OperatorDeclaration
                // Roslyn reads `methods` for local functions: `local_functions` has no effect.
                | SyntaxKind::LocalFunctionStatement,
            ) => Some(flags.methods),
            Some(SyntaxKind::AccessorDeclaration) => Some(flags.accessors),
            Some(SyntaxKind::LambdaExpression) => {
                let parent_id = cst.nodes[node_id].parent?;
                // An anonymous method, also after modifiers (`async delegate { }`).
                if cst
                    .direct_child_tokens_iter(parent_id)
                    .any(|t| cst.tokens[t].token.is_keyword("delegate"))
                {
                    Some(flags.anonymous_methods)
                } else {
                    Some(flags.lambdas)
                }
            }
            Some(
                SyntaxKind::IfStatement
                | SyntaxKind::ElseClause
                | SyntaxKind::ForStatement
                | SyntaxKind::ForEachStatement
                | SyntaxKind::WhileStatement
                | SyntaxKind::DoStatement
                | SyntaxKind::TryStatement
                | SyntaxKind::CatchClause
                | SyntaxKind::FinallyClause
                | SyntaxKind::UsingStatement
                | SyntaxKind::LockStatement
                | SyntaxKind::FixedStatement
                | SyntaxKind::CheckedStatement
                | SyntaxKind::UnsafeStatement
                | SyntaxKind::SwitchSection,
            ) => Some(flags.control_blocks),
            // A standalone block (in a block, at top level or after a label) is no control
            // block for Roslyn (`IsControlBlock`): no option applies and
            // `TokenBasedFormattingRule` always puts its `{` on a new line.
            Some(
                SyntaxKind::Block | SyntaxKind::CompilationUnit | SyntaxKind::LabeledStatement,
            ) => Some(true),
            _ => Some(flags.control_blocks),
        },

        // Property patterns (`{ Prop: 1 }`) and switch expressions are not governed by the 12 flags.
        _ => None,
    }
}

/// Whether token `j` is the `(` of a deconstruction declaration's designation after `var`
/// (`var (a, b) = F()`, `foreach (var (a, b) in x)`; not a `var (a, b)` pattern):
/// `IsOpenParenInVarDeconstructionDeclaration`, one space with `ForceSpaces`, which joins
/// the lines.
fn is_var_deconstruction_paren(cst: &CstIndex<'_>, j: usize) -> bool {
    let entry = &cst.tokens[j];
    let before = &cst.tokens[j - 1];
    entry.token.kind == SyntaxKind::OpenParen
        && cst.nodes[entry.parent].kind == SyntaxKind::TupleExpression
        && cst.nodes[entry.parent].first_tok == j
        && before.token.text == "var"
        && cst.nodes[entry.parent].parent == Some(before.parent)
        && match cst.nodes[before.parent].kind {
            SyntaxKind::TupleExpression => cst.nodes[before.parent].first_tok == j - 1,
            SyntaxKind::ForEachStatement => true,
            _ => false,
        }
}

/// Whether the gap before token `j` is one `SpacingFormattingRule` gives no space with
/// `ForceSpaces`, which joins the lines: around the `..` of a range expression on the side of
/// an operand (`a..b`, `a..`, `..b`; not a spread `[.. a]` nor a slice pattern) and after
/// the `^` of an index expression.
fn range_or_index_gap(cst: &CstIndex<'_>, j: usize) -> bool {
    let i = j - 1;
    let range_or_index = |tok: usize, texts: &[&str]| {
        let entry = &cst.tokens[tok];
        if entry.token.kind != SyntaxKind::Operator || !texts.contains(&entry.token.text.as_str()) {
            return None;
        }
        let parent = entry.parent;
        let kind = cst.nodes[parent].kind;
        match kind {
            // The operator right after the left operand (the `..` of a slice pattern in
            // `x is [1, ..]` is a token of the `is` expression).
            SyntaxKind::BinaryExpression | SyntaxKind::PostfixUnaryExpression
                if entry.token.text == ".."
                    && matches!(
                        cst.nodes[parent].node.children().get(1),
                        Some(csfmt_syntax::SyntaxElement::Token(t)) if t.range == entry.token.range
                    ) =>
            {
                Some(kind)
            }
            SyntaxKind::PrefixUnaryExpression
                if cst.nodes[parent].first_tok == tok
                    && cst.nodes[parent].last_tok > tok + 1
                    && cst.parent_kind(parent) != Some(SyntaxKind::CollectionExpression) =>
            {
                Some(kind)
            }
            _ => None,
        }
    };
    // `a ..`: the left operand of a range.
    matches!(
        range_or_index(j, &[".."]),
        Some(SyntaxKind::BinaryExpression | SyntaxKind::PostfixUnaryExpression)
    ) || matches!(
        // `.. b`, `^ b`: the right operand of a range, the operand of an index.
        range_or_index(i, &["..", "^"]),
        Some(SyntaxKind::BinaryExpression | SyntaxKind::PrefixUnaryExpression)
    )
}

/// The directive for the line break before `else`, `catch` or `finally`: always a Roslyn
/// line operation that the suppress operations veto (in exact mode, every proposed line
/// break is vetoed that way anyway).
fn clause_line_break(exact: bool) -> GapDirective {
    if exact { GapDirective::EnsureNewline } else { GapDirective::RoslynLineBreak }
}

fn inside_single_line_brace_container(cst: &CstIndex<'_>, mut node_id: usize) -> bool {
    while let Some(parent) = cst.nodes[node_id].parent {
        if let Some((open_idx, close_idx)) = cst.brace_pair(parent)
            && !cst.has_line_break_between(open_idx, close_idx)
        {
            return true;
        }
        node_id = parent;
    }
    false
}

fn is_object_initializer(cst: &CstIndex<'_>, node_id: usize) -> bool {
    // (The initializer of a `with` expression is always a `WithInitializerExpression`, which
    // the brace rules treat like an object initializer, also when empty: `with { }`.)
    // (An empty `{ }` after `new T(...)` or `new(...)` is an `ObjectInitializerExpression` too.)
    cst.parent_kind(node_id) == Some(SyntaxKind::WithExpression)
        || cst
            .direct_child_nodes_iter(node_id)
            .any(|c| cst.nodes[c].kind == SyntaxKind::AssignmentExpression)
        || (cst.parent_kind(node_id) == Some(SyntaxKind::ObjectCreationExpression)
            && cst
                .brace_pair(node_id)
                .is_some_and(|(open, close)| open + 1 == close))
}

fn can_pull_open_brace_onto_prev_line(cst: &CstIndex<'_>, open_idx: usize) -> bool {
    if open_idx == 0 {
        return false;
    }
    let prev = cst.tokens[open_idx - 1].token;
    // `for (;;) {`: SpacingFormattingRule's `IsEmptyForStatement` branch answers for every
    // token after one of an empty for statement, `)` before the body included, with
    // `ForceSpacesIfOnSingleLine` (before `NewLineUserSettingFormattingRule` can force the
    // space): a `{` on the next line stays there.
    if prev.kind == SyntaxKind::CloseParen {
        let parent = cst.tokens[open_idx - 1].parent;
        if cst.nodes[parent].kind == SyntaxKind::ForStatement
            && crate::spacing::is_empty_for_statement(cst, parent)
        {
            return false;
        }
    }
    // A block directly in a switch section is a control block (`IsControlBlock`): with
    // `control_blocks` off, `NewLineUserSettingFormattingRule` replaces the `; *` line
    // operation with none and forces the space, so `F(); {` joins too.
    if prev.kind == SyntaxKind::Semicolon {
        let block = cst.tokens[open_idx].parent;
        if cst.nodes[block].kind == SyntaxKind::Block
            && cst.parent_kind(block) == Some(SyntaxKind::SwitchSection)
        {
            return true;
        }
    }
    // Do not pull a standalone `{` onto a previous statement's `;`, `{`, `,`, or `:` (except `case`?).
    !matches!(
        prev.kind,
        SyntaxKind::Semicolon | SyntaxKind::OpenBrace | SyntaxKind::Comma
    )
}

/// Whether the `{` of a property pattern joins the previous line with
/// `object_collection_array_initializers` off. `NewLineUserSettingFormattingRule` then gives
/// the pair no line operation (overriding the `,` of a switch expression's) and forces one
/// space (`ForceSpaces`), except before the `{` that starts a switch expression arm whose
/// pattern is that recursive pattern (`ForceSpacesIfOnSingleLine`). `SpacingFormattingRule`
/// comes first in the chain and answers itself (keeping the line break) after the `(` of a
/// parenthesized pattern or of a positional pattern after a type (`C(`; a leading one is
/// left alone, as a tuple: `(\n{` joins as `( {`), the `[` or a `,` of a list pattern, `and` / `or` and
/// `not`.
fn can_pull_pattern_open_brace(
    cst: &CstIndex<'_>,
    roles: &crate::patterns::PatternRoles,
    open_idx: usize,
    close_idx: usize,
    has_close: bool,
) -> bool {
    use crate::patterns::PatternRole;
    if matches!(
        roles.get(open_idx - 1),
        Some(
            PatternRole::PositionalOpen { leading: false }
                | PatternRole::ParenOpen
                | PatternRole::ListOpen
                | PatternRole::ListComma
                | PatternRole::Combinator
                | PatternRole::Not
        )
    ) {
        return false;
    }
    let holder = cst.tokens[open_idx].parent;
    if cst.nodes[holder].kind == SyntaxKind::SwitchExpressionArm
        && cst.nodes[holder].first_tok == open_idx
    {
        // `{ A: 1 } =>`, `{ A: 1 } when`, `{ A: 1 } x =>`: the arm's pattern is the
        // recursive pattern itself (not `{ A: 1 } or { B: 2 }`).
        if !has_close {
            return false;
        }
        let mut next = close_idx + 1;
        if cst
            .tokens
            .get(next)
            .is_some_and(|t| t.token.kind == SyntaxKind::Identifier && t.token.text != "when")
        {
            next += 1;
        }
        let direct = cst
            .tokens
            .get(next)
            .is_none_or(|t| matches!(t.token.text.as_str(), "=>" | "when"));
        return !direct;
    }
    // (Elsewhere the generic exclusions hold: a `,` or `{` before the pattern only starts a
    // switch expression arm, handled above, or a positional subpattern, which joins.)
    if cst.tokens[open_idx - 1].token.kind == SyntaxKind::Comma {
        return true;
    }
    can_pull_open_brace_onto_prev_line(cst, open_idx)
}

fn should_expand_initializer_members(
    cst: &CstIndex<'_>,
    node_id: usize,
    options: &FormatOptions,
) -> bool {
    if cst.nodes[node_id].kind != SyntaxKind::InitializerExpression {
        return false;
    }
    let parent_kind = cst.parent_kind(node_id);
    let is_anon = parent_kind == Some(SyntaxKind::AnonymousObjectCreationExpression);

    let option_enabled = if is_anon {
        options.new_line_before_members_in_anonymous_types
    } else if parent_kind == Some(SyntaxKind::WithExpression) {
        // A `with { }` initializer is a `WithInitializerExpression`: the user-setting rule
        // only overrides commas of `ObjectInitializerExpression`, so its commas keep
        // `TokenBasedFormattingRule`'s `IsCommaInInitializerExpression` line (1, preserve)
        // whatever `csharp_new_line_before_members_in_object_initializers` says.
        true
    } else if parent_kind == Some(SyntaxKind::ObjectCreationExpression) {
        // Object initializer vs collection initializer: object initializers contain `Prop = val`
        // (`AssignmentExpression`) members.
        is_object_initializer(cst, node_id)
            && options.new_line_before_members_in_object_initializers
    } else {
        false
    };

    if !option_enabled {
        return false;
    }

    let Some((open_idx, close_idx)) = cst.brace_pair(node_id) else {
        return false;
    };
    // (A line break inside a token, a multi-line raw string, does not count.)
    let already_multiline = cst.has_line_break_between(open_idx, close_idx);

    // Roslyn preserves single-line object/anonymous initializers when `preserve_single_line_blocks`
    // is enabled (and expands their members when already multiline or when single-line blocks are disabled).
    if !already_multiline && options.preserve_single_line_blocks {
        return false;
    }

    let commas = cst.direct_child_tokens_of_kind(node_id, SyntaxKind::Comma);
    let has_multiple_members = commas.iter().any(|&c| c + 1 < close_idx);

    has_multiple_members || already_multiline
}

fn is_embedded_statement_parent(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::IfStatement
            | SyntaxKind::ElseClause
            | SyntaxKind::ForStatement
            | SyntaxKind::ForEachStatement
            | SyntaxKind::WhileStatement
            | SyntaxKind::DoStatement
            | SyntaxKind::UsingStatement
            | SyntaxKind::LockStatement
            | SyntaxKind::FixedStatement
    )
}

/// `csharp_preserve_single_line_statements = false`, matching Roslyn: statements (and
/// `switch` labels) sharing a line are split, except inside a preserved single-line
/// block. Member declarations and accessors are never split by this option.
fn handle_single_line_statements(
    cst: &CstIndex<'_>,
    node_id: usize,
    options: &FormatOptions,
    directives: &mut BTreeMap<usize, GapDirective>,
) {
    let kind = cst.nodes[node_id].kind;
    match kind {
        // `lbl: F();` → the statement goes below its label (not in a one-line block).
        SyntaxKind::LabeledStatement => {
            let in_one_line_block = cst.nodes[node_id].parent.is_some_and(|parent| {
                cst.nodes[parent].kind == SyntaxKind::Block
                    && options.preserve_single_line_blocks
                    && cst
                        .brace_pair(parent)
                        .is_some_and(|(open, close)| !cst.has_line_break_between(open, close))
            });
            if let Some(stmt) = cst
                .direct_child_nodes_iter(node_id)
                .find(|&c| cst.nodes[c].kind.is_statement())
                && !in_one_line_block
            {
                set_directive(directives, cst.nodes[stmt].first_tok, GapDirective::EnsureNewline);
            }
        }
        SyntaxKind::SwitchStatement => {
            let sections: Vec<usize> = cst
                .direct_child_nodes_iter(node_id)
                .filter(|&c| cst.nodes[c].kind == SyntaxKind::SwitchSection)
                .collect();
            for &section in sections.iter().skip(1) {
                let first = cst.nodes[section].first_tok;
                if first > 0 && first < cst.tokens.len() {
                    set_directive(directives, first, GapDirective::EnsureNewline);
                }
            }
        }
        SyntaxKind::Block
        | SyntaxKind::SwitchSection
        | SyntaxKind::CompilationUnit
        | SyntaxKind::NamespaceDeclaration
        | SyntaxKind::FileScopedNamespaceDeclaration => {
            if kind == SyntaxKind::Block
                && options.preserve_single_line_blocks
                && cst
                    .brace_pair(node_id)
                    .is_some_and(|(open, close)| !cst.has_line_break_between(open, close))
            {
                return;
            }
            let children = cst.direct_child_nodes(node_id);
            for window in children.windows(2) {
                let first_k = cst.nodes[window[0]].kind;
                let second_k = cst.nodes[window[1]].kind;
                let is_stmt_pair = (first_k.is_statement() || first_k == SyntaxKind::SwitchLabel)
                    && (second_k.is_statement() || second_k == SyntaxKind::SwitchLabel);
                // `case X: {`, `case X: F(); {`: `NewLineUserSettingFormattingRule` replaces
                // the `: *` or `; *` line operation of the `{` of a block in a switch section
                // (a control block) with `control_blocks`'s, which the brace rules apply.
                if kind == SyntaxKind::SwitchSection && second_k == SyntaxKind::Block {
                    continue;
                }
                if is_stmt_pair {
                    let next_tok = cst.nodes[window[1]].first_tok;
                    // After a block's `}`, the `} *` line operation decides alone
                    // (`{ } while (x) F();` stays on one line).
                    if next_tok > 0 && closes_block_like(cst, next_tok - 1) {
                        continue;
                    }
                    if next_tok > 0 && next_tok < cst.tokens.len() {
                        set_directive(directives, next_tok, GapDirective::EnsureNewline);
                    }
                }
            }
        }
        SyntaxKind::IfStatement
        | SyntaxKind::ElseClause
        | SyntaxKind::ForStatement
        | SyntaxKind::ForEachStatement
        | SyntaxKind::WhileStatement
        | SyntaxKind::DoStatement
        | SyntaxKind::LockStatement
        | SyntaxKind::UsingStatement
        | SyntaxKind::FixedStatement => {
            // Inside a preserved single-line block (`add { if (v) F(v); }`) Roslyn leaves
            // embedded statements on the same line.
            if options.preserve_single_line_blocks && inside_single_line_brace_container(cst, node_id)
            {
                return;
            }
            let children = cst.direct_child_nodes(node_id);
            for child_id in children {
                let ck = cst.nodes[child_id].kind;
                if ck.is_statement() && ck != SyntaxKind::Block {
                    if kind == SyntaxKind::ElseClause && ck == SyntaxKind::IfStatement {
                        continue;
                    }
                    let first_tok = cst.nodes[child_id].first_tok;
                    if first_tok > 0 && first_tok < cst.tokens.len() {
                        set_directive(directives, first_tok, GapDirective::EnsureNewline);
                    }
                    // `do F(); while (x);`: the `while` goes below the embedded statement too.
                    let after = cst.nodes[child_id].last_tok;
                    if kind == SyntaxKind::DoStatement
                        && after < cst.tokens.len()
                        && cst.tokens[after].token.is_keyword("while")
                    {
                        set_directive(directives, after, GapDirective::EnsureNewline);
                    }
                }
            }
        }
        _ => {}
    }
}

/// For the `{` of a lambda block, the leading whitespace of the line where the lambda starts.
fn lambda_brace_line_indent<'s>(cst: &CstIndex<'_>, source: &'s str, brace_idx: usize) -> Option<&'s str> {
    let token = &cst.tokens[brace_idx];
    if token.token.kind != SyntaxKind::OpenBrace {
        return None;
    }
    let block = &cst.nodes[token.parent];
    if block.kind != SyntaxKind::Block {
        return None;
    }
    let lambda = &cst.nodes[block.parent?];
    if lambda.kind != SyntaxKind::LambdaExpression {
        return None;
    }
    let lambda_start = cst.tokens[lambda.first_tok].token.range.start;
    let line_start = source[..lambda_start].rfind('\n').map_or(0, |i| i + 1);
    let indent_len = source[line_start..]
        .bytes()
        .take_while(|b| *b == b' ' || *b == b'\t')
        .count();
    Some(&source[line_start..line_start + indent_len])
}

/// The group of a using directive for `dotnet_separate_import_directive_groups`: its form
/// (plain, `static` or alias) and, except for aliases, the first segment of its name.
fn using_group(cst: &CstIndex<'_>, node_id: usize) -> (u8, String) {
    let node = &cst.nodes[node_id];
    let texts: Vec<&str> = (node.first_tok..node.last_tok)
        .map(|i| cst.tokens[i].token.text.as_str())
        .collect();
    let mut i = 0;
    if texts.first() == Some(&"global") {
        i += 1;
    }
    i += 1; // `using`
    let mut form = 0;
    if texts.get(i) == Some(&"static") {
        form = 1;
        i += 1;
    } else if texts.get(i + 1) == Some(&"=") {
        // Aliases form a single group.
        return (2, String::new());
    }
    let mut first = texts.get(i).copied().unwrap_or("").to_string();
    if texts.get(i + 1) == Some(&"::") {
        first.push_str("::");
        first.push_str(texts.get(i + 2).copied().unwrap_or(""));
    }
    (form, first)
}

/// When the trivia before `token` holds a line break and ends, on `token`'s line, with block
/// comments followed by `token`, the end of the last comment. Like Roslyn's trivia
/// formatter (`[multi-line comment] [whitespace] [token]` with a new-line operation between
/// the two tokens), a comment spanning lines counts: `/*\n */ F();` gets `F();` on its own
/// line too.
fn block_comment_before_on_its_line(prev: &SyntaxToken, token: &SyntaxToken) -> Option<usize> {
    let gap: Vec<&SyntaxTrivia> = prev
        .trailing_trivia
        .iter()
        .chain(token.leading_trivia.iter())
        .collect();
    let tail_start = gap
        .iter()
        .rposition(|t| t.kind == SyntaxKind::EndOfLine)
        .map_or(0, |i| i + 1);
    let mut line_break = tail_start > 0;
    let mut comment_end = None;
    for t in &gap[tail_start..] {
        match t.kind {
            SyntaxKind::Whitespace => {}
            SyntaxKind::MultiLineComment => {
                line_break |= t.text.contains('\n') || t.text.contains('\r');
                comment_end = Some(t.range.end);
            }
            _ => return None,
        }
    }
    comment_end.filter(|_| line_break)
}

/// Whether the token at `idx` starts a statement, a member, an attribute list, an
/// `else`/`catch`/`finally` clause, or is a block or type brace: tokens Roslyn puts at the
/// start of a line.
fn starts_structural_line(cst: &CstIndex<'_>, idx: usize) -> bool {
    let token = cst.tokens[idx].token;
    let mut node = cst.tokens[idx].parent;
    if matches!(token.kind, SyntaxKind::OpenBrace | SyntaxKind::CloseBrace) {
        let kind = cst.nodes[node].kind;
        return kind == SyntaxKind::Block
            || kind.is_member_declaration()
            || matches!(
                kind,
                SyntaxKind::NamespaceDeclaration | SyntaxKind::SwitchStatement
            );
    }
    loop {
        let entry = &cst.nodes[node];
        if entry.first_tok != idx {
            return false;
        }
        let kind = entry.kind;
        if kind.is_statement()
            || kind.is_member_declaration()
            || matches!(
                kind,
                SyntaxKind::ElseClause | SyntaxKind::CatchClause | SyntaxKind::FinallyClause
            )
        {
            return true;
        }
        match entry.parent {
            Some(parent) => node = parent,
            None => return false,
        }
    }
}

fn make_insert_newline_edit(
    cst: &CstIndex<'_>,
    source: &str,
    prev_idx: usize,
    next_idx: usize,
    eol: &str,
) -> Option<TextEdit> {
    let prev_tok = cst.tokens[prev_idx].token;
    let next_tok = cst.tokens[next_idx].token;

    // The new line starts at the indentation of the line the token was on: Roslyn anchors the
    // rest of its statement to the first token of that line (`AddAnchorIndentationOperation`
    // takes `FirstTokenOfBaseTokenLine` in the original text), so the indentation pass moves
    // its continuation lines by that line's delta.
    let indent = line_indent_before(source, next_tok.range.start);
    if !cst.has_comment_or_directive_between(prev_idx, next_idx) {
        return Some(TextEdit {
            range: TextRange::new(prev_tok.range.end, next_tok.range.start),
            replacement: format!("{eol}{indent}"),
        });
    }

    // Inline comment (e.g. `foo() /* note */ {`): keep the comment on the previous line
    // and insert the newline right after the last comment trivia.
    let mut after_comment = prev_tok.range.end;
    for trivia in prev_tok
        .trailing_trivia
        .iter()
        .chain(next_tok.leading_trivia.iter())
    {
        if matches!(
            trivia.kind,
            SyntaxKind::SingleLineComment
                | SyntaxKind::MultiLineComment
                | SyntaxKind::XmlDocComment
                | SyntaxKind::PreprocessorDirective
        ) {
            after_comment = trivia.range.end;
        }
    }

    Some(TextEdit {
        range: TextRange::new(after_comment, next_tok.range.start),
        replacement: format!("{eol}{indent}"),
    })
}

/// Columns a joined `else`, `catch` or `finally` moves (`} else` from `}\n else`), with the
/// token range of its clause: Roslyn anchors the clause's statement to that keyword (the
/// first token of its line in the original text), so the clause's continuation lines move
/// by the keyword's column change (`AnchorIndentationOperation`).
fn joined_clause_shift(
    cst: &CstIndex<'_>,
    source: &str,
    prev_idx: usize,
    next_idx: usize,
    options: &FormatOptions,
) -> Option<(usize, usize, isize)> {
    let token = cst.tokens[next_idx].token;
    if !["else", "catch", "finally"].iter().any(|k| token.is_keyword(k)) {
        return None;
    }
    let clause = &cst.nodes[cst.tokens[next_idx].parent];
    if clause.first_tok != next_idx
        || !matches!(
            clause.kind,
            SyntaxKind::ElseClause | SyntaxKind::CatchClause | SyntaxKind::FinallyClause
        )
    {
        return None;
    }
    let old_col = visual_col(source, token.range.start, options.tab_width)?;
    let prev = cst.tokens[prev_idx].token;
    let new_col = visual_col_any(source, prev.range.end, options.tab_width) + 1;
    let shift = new_col as isize - old_col as isize;
    (shift != 0).then_some((next_idx, clause.last_tok, shift))
}

/// The column of byte offset `pos` when only whitespace precedes it on its line.
fn visual_col(source: &str, pos: usize, tab_width: usize) -> Option<usize> {
    let line_start = source[..pos].rfind(['\n', '\r']).map_or(0, |i| i + 1);
    let prefix = &source[line_start..pos];
    prefix
        .bytes()
        .all(|b| b == b' ' || b == b'\t')
        .then(|| visual_col_any(source, pos, tab_width))
}

/// The column of byte offset `pos` (tabs to the next multiple of `tab_width`).
fn visual_col_any(source: &str, pos: usize, tab_width: usize) -> usize {
    let line_start = source[..pos].rfind(['\n', '\r']).map_or(0, |i| i + 1);
    source[line_start..pos].chars().fold(0, |col, c| {
        if c == '\t' {
            col + tab_width.max(1) - col % tab_width.max(1)
        } else {
            col + 1
        }
    })
}

/// Shifts the lines of each joined clause's header that start with a token (after its first
/// line, before its first block) by the clause's shift, leaving lines that another edit
/// rewrites and lines of a frozen initializer alone. The indentation pass then keeps the shift on continuation lines it
/// moves relative to their statement, and recomputes the others.
fn apply_clause_shifts(
    cst: &CstIndex<'_>,
    source: &str,
    frozen: &FrozenInitializers,
    shifts: &[(usize, usize, isize)],
    edits: &mut Vec<TextEdit>,
) {
    if shifts.is_empty() {
        return;
    }
    let mut extra = Vec::new();
    for &(first, end, shift) in shifts {
        let first_line_end = source[cst.tokens[first].token.range.start..]
            .find(['\n', '\r'])
            .map_or(source.len(), |i| i + cst.tokens[first].token.range.start);
        for idx in first + 1..end.min(cst.tokens.len()) {
            // Only the clause's header lines (`else if (a &&\n b)`, `catch (E e) when (...)`):
            // a block's lines get their own indentation.
            if cst.tokens[idx].token.kind == SyntaxKind::OpenBrace
                && cst.nodes[cst.tokens[idx].parent].kind == SyntaxKind::Block
            {
                break;
            }
            let start = cst.tokens[idx].token.range.start;
            if start < first_line_end || frozen.freezes_line_starting_at(idx) {
                continue;
            }
            let line_start = source[..start].rfind(['\n', '\r']).map_or(0, |i| i + 1);
            let ws = &source[line_start..start];
            // Nor an embedded statement starting its own line (`else\n    x = F(\n 1);`): it
            // gets a line operation and anchors its own continuation lines.
            if ws.bytes().all(|b| b == b' ' || b == b'\t') && starts_statement(cst, idx) {
                break;
            }
            if !ws.bytes().all(|b| b == b' ' || b == b'\t')
                || edits
                    .iter()
                    .any(|e| e.range.start <= start && line_start <= e.range.end)
            {
                continue;
            }
            if shift > 0 {
                extra.push(TextEdit {
                    range: TextRange::new(line_start, line_start),
                    replacement: " ".repeat(shift as usize),
                });
            } else {
                let removable = ws.bytes().rev().take_while(|&b| b == b' ').count();
                let n = removable.min(shift.unsigned_abs());
                if n > 0 {
                    extra.push(TextEdit {
                        range: TextRange::new(start - n, start),
                        replacement: String::new(),
                    });
                }
            }
        }
    }
    edits.extend(extra);
}

/// Whether token `idx` is the first token of a statement.
fn starts_statement(cst: &CstIndex<'_>, idx: usize) -> bool {
    let mut node = Some(cst.tokens[idx].parent);
    while let Some(id) = node {
        if cst.nodes[id].first_tok != idx {
            return false;
        }
        if cst.nodes[id].kind.is_statement() {
            return true;
        }
        node = cst.nodes[id].parent;
    }
    false
}

/// The leading whitespace of the line holding byte offset `pos`.
fn line_indent_before(source: &str, pos: usize) -> &str {
    let line_start = source[..pos].rfind(['\n', '\r']).map_or(0, |i| i + 1);
    let len = source[line_start..pos]
        .bytes()
        .take_while(|b| *b == b' ' || *b == b'\t')
        .count();
    &source[line_start..line_start + len]
}
