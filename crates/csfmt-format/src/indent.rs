//! Pass 4a: CST-guided contextual indentation (`indent_style`, `indent_size`, `csharp_indent_*`).
//!
//! Combines Roslyn's structural block indentation with anchor-relative indentation for
//! multiline continuations (fluent chains, arguments, parameters, conditions, lambdas,
//! and collection expressions).

use csfmt_config::{FormatOptions, IndentStyle, LabelIndentation};
use csfmt_syntax::{Parse, SyntaxError, SyntaxKind, SyntaxToken, SyntaxTrivia};

use crate::indentation_tree::{OriginalLayout, TokenColumns};
use crate::cst::{
    CstIndex, FrozenInitializers, LineMap, MissingTokens, PatternBraces, SkippedTokens,
    SuppressedParameters,
    is_collection_initializer,
    overlaps_any_error,
};

/// Computes and applies CST-guided indentation line by line, preserving multiline string
/// literals untouched and preserving relative indentation inside multiline `/* ... */` comments
/// and anchored expression continuations.
pub(crate) fn format_indent(
    source: &str,
    parse: &Parse,
    options: &FormatOptions,
    original: &OriginalLayout<'_>,
) -> String {
    if source.is_empty() {
        return String::new();
    }
    let cst = CstIndex::build(parse.syntax());
    format_indent_with_cst(source, &cst, parse, options, original)
}

/// `cst` is the index of `parse`, the parse of `source`. `original` is the document before the whitespace passes, whose layout decides where
/// Roslyn leaves some comments.
pub(crate) fn format_indent_with_cst<'a>(
    source: &str,
    cst: &CstIndex<'a>,
    parse: &Parse,
    options: &FormatOptions,
    original: &OriginalLayout<'_>,
) -> String {
    if source.is_empty() {
        return String::new();
    }
    let errors = parse.errors();

    let line_map = LineMap::new(source);
    let num_lines = line_map.line_count();
    // Like Roslyn, one indentation level is always `indent_size` columns; with
    // `indent_style = tab` those columns are then emitted as tabs of `tab_width`.
    let unit_cols = options.indent_size.max(1);

    // 1. Identify lines strictly inside multiline string literals (raw `"""..."""`, verbatim `@"..."`).
    let mut protected_lines = vec![false; num_lines];
    // Lines of inactive `#if` branches are left exactly as they are, whitespace-only lines
    // included (Roslyn never formats disabled text). Only a file with directives has any.
    if source.contains('#') {
        for entry in cst.tokens.iter().map(|e| e.token).chain(cst.eof) {
            for trivia in &entry.leading_trivia {
                if trivia.kind == SyntaxKind::DisabledText && !trivia.range.is_empty() {
                    let start_line = line_map.line_of(trivia.range.start);
                    let end_line = line_map.line_of(trivia.range.end - 1);
                    for slot in &mut protected_lines[start_line..=end_line] {
                        *slot = true;
                    }
                }
            }
        }
    }
    // Lines of an interpolated string that start inside the expression of a hole (by the
    // string token's index): Roslyn sees tokens there, which move with their anchor.
    let mut hole_lines: Vec<Option<usize>> = vec![None; num_lines];
    for (idx, entry) in cst.tokens.iter().enumerate() {
        if entry.token.kind == SyntaxKind::StringLiteral && !entry.token.range.is_empty() {
            let start_line = line_map.line_of(entry.token.range.start);
            let end_line = line_map.line_of(entry.token.range.end.saturating_sub(1));
            for slot in protected_lines
                .iter_mut()
                .take(end_line + 1)
                .skip(start_line + 1)
            {
                *slot = true;
            }
            if end_line > start_line {
                mark_hole_lines(entry.token, idx, &line_map, start_line, end_line, &mut hole_lines);
            }
        }
    }

    // Also protect lines inside severe syntax-error spans (e.g., unclosed blocks) if braces are broken.
    let has_unclosed_block_error = errors
        .iter()
        .any(|e| e.message.contains("unclosed") || e.message.contains("expected '}'"));
    // Missing and skipped tokens do not keep their line: Roslyn only leaves the gap around a
    // missing token (`MissingTokens`) and the trivia holding a skipped token (`SkippedTokens`)
    // as written, so the first token of a line with one later on is indented like any other.
    let protecting_errors: Vec<SyntaxError> = errors
        .iter()
        .filter(|e| e.recovery == csfmt_syntax::Recovery::None)
        .cloned()
        .collect();

    // Precompute original leading indentation columns for every line (tab stops; token lines
    // after plain whitespace are measured again below, like Roslyn).
    let mut orig_cols: Vec<usize> = (0..num_lines)
        .map(|l| {
            let content = line_map.line_content(l);
            let indent = content.len() - content.trim_start_matches(csfmt_syntax::is_horizontal_whitespace).len();
            visual_col_at(content, indent, options.tab_width)
        })
        .collect();

    // 2. Map every line to its starting token or trivia anchor, and record multiline `/* ... */` comments.
    enum LineAnchor<'a> {
        None,
        Token(usize),
        LeadingTrivia {
            trivia: &'a SyntaxTrivia,
            /// Index of owning token in `cst.tokens`, or `None` if owned by `Eof`.
            owner_tok: Option<usize>,
        },
        MultilineCommentContinuation {
            open_line: usize,
            orig_open_cols: usize,
            start: CommentStart,
        },
    }

    let mut anchors: Vec<LineAnchor<'_>> = (0..num_lines).map(|_| LineAnchor::None).collect();
    let mut first_tok_on_line: Vec<Option<usize>> = vec![None; num_lines];

    // Where a `/* */` comment starts, for the column delta of its continuation lines:
    // `prev_tok` is the token before it.
    let comment_start = |trivia: &SyntaxTrivia, prev_tok: Option<usize>| -> CommentStart {
        let line = line_map.line_of(trivia.range.start);
        let before = &source[line_map.starts[line]..trivia.range.start];
        if before.trim_start_matches(csfmt_syntax::is_horizontal_whitespace).is_empty() {
            CommentStart::FirstOnLine
        } else if prev_tok.is_some_and(|p| {
            line_map.line_of(cst.tokens[p].token.range.end.saturating_sub(1)) == line
        }) {
            CommentStart::AfterToken
        } else {
            CommentStart::AfterTrivia
        }
    };
    // Record leading trivia anchors (for comments and preprocessor directives starting a line).
    let record_leading_trivia =
        |anchors: &mut [LineAnchor<'a>], tok: &'a SyntaxToken, owner_tok: Option<usize>| {
            for trivia in &tok.leading_trivia {
                match trivia.kind {
                    SyntaxKind::Whitespace | SyntaxKind::EndOfLine => continue,
                    SyntaxKind::MultiLineComment => {
                        if trivia.range.is_empty() {
                            continue;
                        }
                        let start_line = line_map.line_of(trivia.range.start);
                        let end_line = line_map.line_of(trivia.range.end.saturating_sub(1));
                        if matches!(anchors[start_line], LineAnchor::None) {
                            anchors[start_line] = LineAnchor::LeadingTrivia { trivia, owner_tok };
                        }
                        if end_line > start_line {
                            let orig_open_cols = orig_cols[start_line];
                            let start = comment_start(trivia, owner_tok.unwrap_or(cst.tokens.len()).checked_sub(1));
                            for slot in anchors.iter_mut().take(end_line + 1).skip(start_line + 1) {
                                *slot = LineAnchor::MultilineCommentContinuation {
                                    open_line: start_line,
                                    orig_open_cols,
                                    start,
                                };
                            }
                        }
                    }
                    SyntaxKind::SingleLineComment
                    | SyntaxKind::XmlDocComment
                    | SyntaxKind::PreprocessorDirective => {
                        let line = line_map.line_of(trivia.range.start);
                        if matches!(anchors[line], LineAnchor::None) {
                            anchors[line] = LineAnchor::LeadingTrivia { trivia, owner_tok };
                        }
                    }
                    _ => {}
                }
            }
            // Also check trailing multiline comments that span multiple lines!
            for trivia in &tok.trailing_trivia {
                if trivia.kind == SyntaxKind::MultiLineComment && !trivia.range.is_empty() {
                    let start_line = line_map.line_of(trivia.range.start);
                    let end_line = line_map.line_of(trivia.range.end.saturating_sub(1));
                    if end_line > start_line {
                        let orig_open_cols = orig_cols[start_line];
                        let start = comment_start(trivia, owner_tok);
                        for slot in anchors.iter_mut().take(end_line + 1).skip(start_line + 1) {
                            *slot = LineAnchor::MultilineCommentContinuation {
                                open_line: start_line,
                                orig_open_cols,
                                start,
                            };
                        }
                    }
                }
            }
        };

    for (tok_idx, entry) in cst.tokens.iter().enumerate() {
        record_leading_trivia(&mut anchors, entry.token, Some(tok_idx));
        let line = line_map.line_of(entry.token.range.start);
        if first_tok_on_line[line].is_none() {
            first_tok_on_line[line] = Some(tok_idx);
        }
        if matches!(anchors[line], LineAnchor::None) {
            anchors[line] = LineAnchor::Token(tok_idx);
        }
    }
    if let Some(eof) = cst.eof {
        record_leading_trivia(&mut anchors, eof, None);
    }
    // Roslyn measures the indentation of a token after plain whitespace counting `tab_width`
    // columns for every tab; after comments or directives it uses tab stops.
    for (line, anchor) in anchors.iter().enumerate() {
        if let LineAnchor::Token(tok_idx) = *anchor
            && cst.tokens[tok_idx].token.leading_trivia.iter().all(|t| {
                matches!(t.kind, SyntaxKind::Whitespace | SyntaxKind::EndOfLine)
            })
        {
            orig_cols[line] = leading_ws_cols(line_map.line_content(line), options.tab_width);
        }
    }

    // Original column and kind of a `//` or `///` comment that ends a line after code or
    // after a block comment (`x = 0; // note`, `*/ // note`).
    let mut trailing_comment_cols: Vec<Option<(usize, SyntaxKind)>> = vec![None; num_lines];
    for entry in cst.tokens.iter().map(|e| e.token).chain(cst.eof) {
        let leading = entry.leading_trivia.iter().map(|t| (t, false));
        for (trivia, trailing) in leading.chain(entry.trailing_trivia.iter().map(|t| (t, true))) {
            if !matches!(trivia.kind, SyntaxKind::SingleLineComment | SyntaxKind::XmlDocComment) {
                continue;
            }
            let line = line_map.line_of(trivia.range.start);
            let offset = trivia.range.start - line_map.starts[line];
            let content = line_map.line_content(line);
            if !trailing && content[..offset].trim().is_empty() {
                continue;
            }
            // (Measured from the line's indentation as `orig_cols` counts it, so that the
            // line's delta moves it with the code before it: an earlier pass can leave spaces
            // before the tabs of a line, which tab stops would absorb.)
            let indent = content.len()
                - content.trim_start_matches(csfmt_syntax::is_horizontal_whitespace).len();
            let col = content[indent.min(offset)..offset].chars().fold(orig_cols[line], |col, ch| {
                if ch == '\t' {
                    col + options.tab_width - col % options.tab_width
                } else {
                    col + 1
                }
            });
            trailing_comment_cols[line] = Some((col, trivia.kind));
        }
    }
    // Target columns of `///` lines that continue a documentation comment starting after
    // code or after a block comment.
    let mut doc_comment_cols: Vec<Option<usize>> = vec![None; num_lines];
    // Target columns of `//` comment lines aligned with a trailing comment above them.
    let mut aligned_comment_cols: Vec<Option<usize>> = vec![None; num_lines];

    // Precompute lines inside mid-construct `#else` / `#elif` branches where the `#if` branch
    // already consumed the enclosing syntax header (e.g. `=> \n#if...\n expr;\n#else\n expr;\n#endif`),
    // storing the pre-`#if` anchor line so we preserve relative indentation cleanly.
    // Only needed when every `#if` branch is parsed as code: when the directives are evaluated
    // like Roslyn does, an active `#else` branch is ordinary code formatted by the usual rules
    // (the inactive branch is disabled text).
    let mid_construct_else_anchor = if options.preprocessor_symbols.is_none() {
        compute_mid_construct_else_anchors(cst, &line_map, num_lines)
    } else {
        vec![None; num_lines]
    };

    // 3. Compute target indentation column for each line top-to-bottom so anchor lines
    //    always have their target column resolved before their continuations.
    let mut line_target_cols: Vec<Option<usize>> = vec![None; num_lines];
    let mut line_indents: Vec<Option<String>> = vec![None; num_lines];

    let frozen = FrozenInitializers::build(cst);
    let missing = MissingTokens::build(cst, errors);
    let pattern_braces = PatternBraces::build(cst, &missing);
    let skipped = SkippedTokens::build(cst, source, errors);
    let declaration_pairs = crate::spacing::suppressed_declaration_gaps(cst, options, true);
    let nesting_cols: Vec<std::cell::Cell<Option<usize>>> = vec![std::cell::Cell::new(None); num_lines];
    let ctx = IndentCtx {
        cst,
        line_map: &line_map,
        orig_cols: &orig_cols,
        first_tok_on_line: &first_tok_on_line,
        options,
        unit_cols,
        pattern_braces: &pattern_braces,
        original,
        for_trivia: std::cell::Cell::new(false),
        suppress_deltas: std::cell::Cell::new(false),
        declaration_pairs: &declaration_pairs,
        nesting_cols: &nesting_cols,
    };
    let declarations = crate::spacing::suppressed_declaration_gaps(cst, options, false);
    let parameters = SuppressedParameters::build(cst, options.preprocessor_symbols.is_some());
    let suppressed_ranges = if source.contains("pragma") {
        crate::suppression::suppressed_ranges(cst.nodes[0].node)
    } else {
        Vec::new()
    };
    let mut path_buf: Vec<usize> = Vec::with_capacity(32);
    let mut cont_lines_buf: Vec<usize> = Vec::with_capacity(16);
    let mut regions: Option<RegionRules> = None;
    let tabs = options.indent_style == IndentStyle::Tab;
    // Column delta of each continuation line of a `/* */` comment.
    let mut cont_delta: Vec<Option<isize>> = vec![None; num_lines];

    for line in 0..num_lines {
        if protected_lines[line] {
            // A line starting inside a hole expression moves with the anchor of the
            // statement or member holding the string (`AnchorOperationCandidate`: no line
            // operation applies to its first token). Not in a frozen initializer, nor a
            // string `format_holes` leaves alone.
            if let Some(tok) = hole_lines[line]
                && !frozen.freezes_inside(tok)
                && !cst.nodes[cst.tokens[tok].parent].in_error
                && let Some(anchor_line) = ctx.anchor_line(tok)
            {
                // (By the anchor line's delta in the anchor phase: in a lambda body the last
                // pass shifts that line after, but not this one, already moved.)
                let delta = ctx.anchor_phase_delta(anchor_line, &line_target_cols);
                if delta != 0 {
                    let cols = (orig_cols[line] as isize + delta).max(0) as usize;
                    line_target_cols[line] = Some(cols);
                    line_indents[line] = Some(render_indent(cols, options));
                }
            }
            continue;
        }
        let content = line_map.line_content(line);
        if is_blank(content) {
            continue;
        }
        if has_unclosed_block_error
            && overlaps_any_error(
                csfmt_syntax::TextRange::new(line_map.starts[line], line_map.content_ends[line]),
                &protecting_errors,
            )
        {
            continue;
        }

        // A comment line Roslyn leaves exactly as it is.
        let mut keeps_comment_text = false;
        ctx.suppress_deltas.set(
            matches!(anchors[line], LineAnchor::Token(t) if declaration_pairs[t]),
        );
        let target_cols = match &anchors[line] {
            LineAnchor::Token(tok_idx)
                if frozen.freezes_line_starting_at(*tok_idx)
                    && !frozen.is_collection_expression_open(cst, *tok_idx) =>
            {
                // With `object_collection_array_initializers = false`, Roslyn shifts some braces
                // of a collection or array initializer with their statement (not the contents).
                let start = (frozen.is_outer_delimiter(*tok_idx)
                    && reindented_collection_brace(cst, *tok_idx, options))
                .then(|| ctx.enclosing_construct_start_line(*tok_idx))
                .flatten();
                // A brace that does not move after comments or directives keeps its text:
                // spacing is suppressed in that trivia (`ComplexTrivia.ShouldFormat`).
                let unmoved_after_trivia = |shift_line: usize| {
                    ctx.line_delta(shift_line, &line_target_cols) == 0
                        && *tok_idx > 0
                        && cst.has_comment_or_directive_between(*tok_idx - 1, *tok_idx)
                };
                if start.is_some_and(unmoved_after_trivia)
                    || frozen
                        .is_outer_delimiter(*tok_idx)
                        .then(|| ctx.shifted_initializer_brace_line(*tok_idx))
                        .flatten()
                        .is_some_and(unmoved_after_trivia)
                {
                    continue;
                }
                // (Not inside a parameter whose attributes span several lines: its suppress
                // operation covers the pair, which `IsSpacingSuppressed(pairIndex)` finds.)
                let edge_anchor = (start.is_none() && !parameters.suppresses_pair_before(*tok_idx))
                    .then(|| frozen.is_collection_expression_edge(cst, *tok_idx))
                    .filter(|&edge| edge)
                    .and_then(|_| ctx.anchor_line(*tok_idx))
                    // (When the anchor does not move, Roslyn leaves the whitespace alone.)
                    .filter(|&anchor| ctx.line_delta(anchor, &line_target_cols) != 0);
                // In a lambda body whose base moves after the anchors, a line anchored to a
                // statement moves only by the statement's delta before that shift (it is then
                // in `previousChangesMap`), and a `}` (a line operation, never anchored) only
                // by the shift.
                let mut anchored_delta = |base_line: usize| {
                    let delta = ctx.line_delta(base_line, &line_target_cols);
                    cst.fill_path_from_root(cst.tokens[*tok_idx].parent, &mut path_buf);
                    match ctx
                        .late_lambda_shift(base_line, &path_buf, &line_target_cols, false)
                        .filter(|&late| late != delta)
                    {
                        Some(late) if cst.tokens[*tok_idx].token.kind == SyntaxKind::CloseBrace => late,
                        Some(late) => delta - late,
                        // (A `}`, and the `{` of an object creation's initializer, are not
                        // anchored: the last pass shifts them with the first relative block
                        // around them whose base moved, in start order: an outer lambda body
                        // before the initializer's own block relative to the line of `new`.)
                        None if cst.tokens[*tok_idx].token.kind == SyntaxKind::CloseBrace
                            || cst.parent_kind(cst.tokens[*tok_idx].parent)
                                == Some(SyntaxKind::ObjectCreationExpression) =>
                        {
                            ctx.outer_block_shift(&path_buf, *tok_idx, &line_target_cols)
                                .unwrap_or(delta)
                        }
                        None => delta,
                    }
                };
                if let Some(start) = start.or(edge_anchor) {
                    (orig_cols[line] as isize + anchored_delta(start)).max(0) as usize
                } else if let Some(new_line) = frozen
                    .is_outer_delimiter(*tok_idx)
                    .then(|| ctx.shifted_initializer_brace_line(*tok_idx))
                    .flatten()
                {
                    (orig_cols[line] as isize + anchored_delta(new_line)).max(0) as usize
                } else if let Some(shift) = frozen
                    .is_outer_delimiter(*tok_idx)
                    .then(|| {
                        cst.fill_path_from_root(cst.tokens[*tok_idx].parent, &mut path_buf);
                        ctx.outer_block_shift(&path_buf, *tok_idx, &line_target_cols)
                    })
                    .flatten()
                {
                    // The braces of a frozen initializer that no anchor moved are not in
                    // `previousChangesMap`, and the pairs ending with them are not
                    // edge-exclusively inside the suppressed span: the last pass shifts them
                    // with a lambda body or an enclosing initializer whose base moved.
                    (orig_cols[line] as isize + shift).max(0) as usize
                } else if *tok_idx > 0 && !cst.has_comment_or_directive_between(*tok_idx - 1, *tok_idx)
                {
                    // No rule moves the line, but Roslyn still rewrites whitespace it cannot
                    // use as it is (`TriviaDataFactory.GetLineBreaksAndIndentation`: tabs
                    // with space indentation, U+00A0, ...) at the column it measures: a tab
                    // is `tab_width` columns, other whitespace than spaces none.
                    leading_ws_cols(content, options.tab_width)
                } else if cst.tokens[*tok_idx].token.kind == SyntaxKind::OpenBracket
                    && frozen.is_outer_delimiter(*tok_idx)
                    && (tabs
                        || shape_analyzer_formats_gap(cst, *tok_idx, &line_map, &line_target_cols, options)
                        || original.gap_has_whitespace_before_line_break(*tok_idx, cst.tokens.len())
                            == Some(true))
                {
                    // Spacing is not suppressed before the `[` of a collection expression (only
                    // between its brackets): when `CodeShapeAnalyzer` asks to format the
                    // comments or directives before it, the trivia formatter keeps the
                    // column of `[` (tab stops) and rewrites its whitespace.
                    orig_cols[line]
                } else {
                    continue;
                }
            }
            // Inside a parameter whose attributes span several lines, no line operation
            // applies: a line keeps its column, unless it starts one of the two edge pairs,
            // which have no spacing suppression for anchors (`IsSpacingSuppressed(pairIndex)`)
            // and then move with their anchor, when no rule gives them a line operation
            // (`AnchorOperationCandidate`; `TokenBasedFormattingRule` gives the token after
            // an attribute list's `]` one).
            LineAnchor::Token(tok_idx) if parameters.suppresses_gap_before(*tok_idx) => {
                let tok = *tok_idx;
                if cst.has_comment_or_directive_between(tok - 1, tok) {
                    continue;
                }
                let after_attributes = cst.tokens[tok - 1].token.kind == SyntaxKind::CloseBracket
                    && cst.nodes[cst.tokens[tok - 1].parent].kind == SyntaxKind::AttributeList;
                let delta = (!parameters.suppresses_pair_before(tok) && !after_attributes)
                    .then(|| ctx.anchor_line(tok))
                    .flatten()
                    .map(|anchor| ctx.line_delta(anchor, &line_target_cols))
                    .filter(|&delta| delta != 0);
                match delta {
                    Some(delta) => (orig_cols[line] as isize + delta).max(0) as usize,
                    None => leading_ws_cols(content, options.tab_width),
                }
            }
            LineAnchor::LeadingTrivia {
                owner_tok: Some(owner),
                ..
            } if parameters.suppresses_gap_before(*owner) => continue,
            // Spacing is suppressed from the gap before a frozen brace initializer's `{`
            // (`ComplexTrivia.ShouldFormat`): its comment lines stay as written.
            LineAnchor::LeadingTrivia {
                owner_tok: Some(owner),
                trivia,
            } if frozen.freezes_inside(*owner)
                || (cst.tokens[*owner].token.kind == SyntaxKind::OpenBrace
                    && frozen.is_outer_delimiter(*owner)) =>
            {
                if !frozen.freezes_inside(*owner) {
                    continue;
                }
                // The comments before the first element or the `]` of a frozen collection
                // expression get its new indentation when its anchor moves (Roslyn rewrites
                // the trivia of that unsuppressed pair). (In a declaration under
                // `csharp_space_around_declaration_statements = ignore` no anchor moves it.)
                let delta = (!declaration_pairs[*owner]
                    && frozen.is_collection_expression_edge(cst, *owner))
                    .then(|| ctx.anchor_line(*owner))
                    .flatten()
                    .map(|anchor| {
                        // (By its anchor's delta in the anchor phase, like the edge token:
                        // without the shift an outer block gives the anchor in the last pass.)
                        let delta = ctx.line_delta(anchor, &line_target_cols);
                        cst.fill_path_from_root(cst.tokens[*owner].parent, &mut path_buf);
                        match ctx
                            .late_lambda_shift(anchor, &path_buf, &line_target_cols, false)
                            .filter(|&late| late != delta)
                        {
                            Some(late) => delta - late,
                            None => delta,
                        }
                    })
                    .filter(|&delta| delta != 0);
                match delta {
                    // (A directive other than `#region` goes to column 0 then, as anywhere
                    // Roslyn formats trivia.)
                    Some(_)
                        if trivia.kind == SyntaxKind::PreprocessorDirective
                            && !directive_keyword(trivia)
                                .is_some_and(|k| k == "region" || k == "endregion") =>
                    {
                        0
                    }
                    // (`#region` and `#endregion` go to the base indentation of their
                    // position, the expression's contents, like those before a frozen `}`.)
                    Some(_) if trivia.kind == SyntaxKind::PreprocessorDirective => {
                        let columns = FormattedColumns {
                            cst,
                            line_map: &line_map,
                            line_target_cols: &line_target_cols,
                            first_tok_on_line: &first_tok_on_line,
                            tab_width: options.tab_width,
                        };
                        let base_before =
                            |tok: usize| original.base_indentation_before(tok, cst.tokens.len(), &columns);
                        let cols = match regions
                            .get_or_insert_with(|| RegionRules::build(cst, parse, options))
                            .rule(trivia.range.start)
                        {
                            RegionRule::Preserve => Some(orig_cols[line]),
                            RegionRule::NotRegion => Some(0),
                            RegionRule::MatchRegion(region_owner) => {
                                base_before(region_owner.unwrap_or(*owner))
                            }
                            RegionRule::Default => base_before(*owner),
                        };
                        match cols {
                            Some(cols) => cols,
                            None => continue,
                        }
                    }
                    Some(delta) => {
                        let owner_line = line_map.line_of(cst.tokens[*owner].token.range.start);
                        (orig_cols[owner_line] as isize + delta).max(0) as usize
                    }
                    None => continue,
                }
            }
            LineAnchor::Token(tok_idx) => {
                if cst.is_in_error_node(*tok_idx)
                    || cst.is_in_preprocessor_token_tree(cst.tokens[*tok_idx].parent)
                    || skipped.keeps_gap_before(*tok_idx)
                {
                    continue;
                }
                if missing.list_comma_before(*tok_idx)
                    && (!cst.tokens[*tok_idx].token.leading_trivia.is_empty()
                        || cst.tokens[*tok_idx - 1].token.trailing_trivia.iter().all(|t| {
                            matches!(t.kind, SyntaxKind::Whitespace | SyntaxKind::EndOfLine)
                        }))
                    && let Some(anchor_line) = ctx.anchor_line(*tok_idx)
                {
                    // Roslyn applies no operation to a token after a missing token, but when
                    // no rule gives the pair a line operation (after a missing `,` between
                    // arguments or parameters; not after a missing `;` or before `}`), its
                    // anchor still moves it (`AnchorOperationCandidate`,
                    // `ApplyAnchorIndentation`): the line keeps its column plus the delta of
                    // its anchor in the anchor phase. (The missing `,` itself starts the line
                    // for Roslyn and moves by that delta too, so a token right after it at
                    // column 0 ends at the delta: see `missing_comma_lines`. Not after a
                    // comment, which leaves the `,` at column 0.)
                    (orig_cols[line] as isize + ctx.anchor_phase_delta(anchor_line, &line_target_cols))
                        .max(0) as usize
                } else if missing.before(*tok_idx)
                    || in_multi_line_attributed_parameter(cst, &line_map, *tok_idx)
                {
                    // Roslyn applies no operation to a token after a missing token, nor in a
                    // suppressed parameter: the line keeps its column (re-emitted with the
                    // configured indent style).
                    orig_cols[line]
                } else if let Some(pre_if_line) = mid_construct_else_anchor[line] {
                    (orig_cols[line] as isize + ctx.line_delta(pre_if_line, &line_target_cols))
                        .max(0) as usize
                } else if let Some(cols) = follows_lambda_body(cst, *tok_idx)
                    .then(|| {
                        original.base_indentation_at(
                            *tok_idx,
                            cst.tokens.len(),
                            &FormattedColumns {
                                cst,
                                line_map: &line_map,
                                line_target_cols: &line_target_cols,
                                first_tok_on_line: &first_tok_on_line,
                                tab_width: options.tab_width,
                            },
                        )
                    })
                    .flatten()
                {
                    // After the `}` of a lambda body, `TokenBasedFormattingRule` gives the
                    // next token a line operation: Roslyn indents it from the indent blocks
                    // around it (`GetBaseIndentation`) instead of leaving it to the anchor of
                    // its statement (`? () =>\n{\n}\n: () =>` puts `:` at the statement's
                    // level).
                    cols
                } else if let Some(anchor) = ctx.empty_statement_anchor_line(*tok_idx) {
                    (orig_cols[line] as isize + ctx.line_delta(anchor, &line_target_cols)).max(0)
                        as usize
                } else if let Some(start) = follows_lambda_attributes(cst, *tok_idx)
                    .then(|| ctx.enclosing_construct_start_line(*tok_idx))
                    .flatten()
                {
                    // Roslyn puts a lambda's parameters (or modifiers), or a type parameter,
                    // starting a line after its attribute lists at the level of the
                    // enclosing statement or member.
                    ctx.line_target(start, &line_target_cols)
                } else {
                    ctx.indent_cols_of_token(
                        *tok_idx,
                        &line_target_cols,
                        &mut path_buf,
                        &mut cont_lines_buf,
                    )
                }
            }
            LineAnchor::LeadingTrivia { trivia, owner_tok } => {
                // Trivia holding a skipped token is left as written (`ComplexTrivia`).
                if skipped.keeps_gap_before(owner_tok.unwrap_or(cst.tokens.len())) {
                    continue;
                }
                // The first comment after a missing token (blank lines may come before it)
                // keeps its column for Roslyn, written with the configured indent style. A
                // `//` line right below it continues its group and follows it (see
                // `aligned_comment_cols`); the comments after go to the next token's column.
                // (Also before the end of the file, after a `}` missing there.)
                let owner = owner_tok.unwrap_or(cst.tokens.len());
                if missing.before(owner)
                    && let Some(owner_token) = cst.tokens.get(owner).map(|e| e.token).or(cst.eof)
                    && owner_token.leading_trivia.iter().all(|piece| {
                        piece.range.start >= trivia.range.start
                            || matches!(piece.kind, SyntaxKind::EndOfLine | SyntaxKind::Whitespace)
                    })
                {
                    // The following `///` lines of a documentation comment there go to its
                    // column (`FormatDocumentComment`).
                    if trivia.kind == SyntaxKind::XmlDocComment {
                        doc_comment_cols[line] = Some(orig_cols[line]);
                    }
                    if trivia.kind == SyntaxKind::SingleLineComment {
                        aligned_comment_cols[line] = Some(orig_cols[line]);
                    }
                    orig_cols[line]
                } else if trivia.kind == SyntaxKind::PreprocessorDirective {
                    let trimmed_after_hash = trivia.text.trim_start_matches('#').trim_start();
                    if trimmed_after_hash.starts_with("region")
                        || trimmed_after_hash.starts_with("endregion")
                    {
                        let rule = regions.get_or_insert_with(|| RegionRules::build(cst, parse, options)).rule(trivia.range.start);
                        let columns = FormattedColumns {
                            cst,
                            line_map: &line_map,
                            line_target_cols: &line_target_cols,
                            first_tok_on_line: &first_tok_on_line,
                            tab_width: options.tab_width,
                        };
                        // Before a token that continues its statement, Roslyn leaves the
                        // trivia alone when each comment and region sits at its base
                        // indentation (see the comments below).
                        let kept = !matches!(rule, RegionRule::Preserve | RegionRule::NotRegion)
                            && owner_tok.is_some_and(|owner| {
                                ctx.continued_construct_start_line(owner).is_some()
                                    && original.keeps_comments(owner, cst.tokens.len(), &columns)
                            });
                        // `MatchRegion`: any other reason `CodeShapeAnalyzer` (or a token that
                        // moves: `ComplexTrivia.WithIndentation`) has to format the
                        // trivia: a line ending with whitespace (a blank line holding
                        // spaces), a comment or region away from its base
                        // indentation.
                        let count = cst.tokens.len();
                        let rewritten = matches!(rule, RegionRule::MatchRegion(_))
                            && owner_tok.is_some_and(|owner| {
                                original.gap_has_whitespace_before_line_break(owner, count)
                                    == Some(true)
                                    || original.comment_off_base_indentation(owner, count, &columns)
                                        == Some(true)
                                    || {
                                        let owner_line = line_map
                                            .line_of(cst.tokens[owner].token.range.start);
                                        first_tok_on_line[owner_line] == Some(owner)
                                            && ctx.indent_cols_of_token(
                                                owner,
                                                &line_target_cols,
                                                &mut path_buf,
                                                &mut cont_lines_buf,
                                            ) != orig_cols[owner_line]
                                    }
                            });
                        // `GetBaseIndentation` at a directive before `owner`: before a token
                        // that continues its statement, the statement's level.
                        let mut base_at = |owner: Option<usize>| {
                            owner
                                .filter(|&o| ctx.continued_construct_start_line(o).is_some())
                                .and_then(|o| original.base_indentation_before(o, cst.tokens.len(), &columns))
                                .unwrap_or_else(|| {
                                    ctx.indent_cols_for_leading_trivia(
                                        owner,
                                        &line_target_cols,
                                        &mut path_buf,
                                        &mut cont_lines_buf,
                                    )
                                })
                        };
                        match if kept { RegionRule::Preserve } else { rule } {
                            // `LineColumnRule.Preserve` keeps the column; the whitespace is
                            // written again when the trivia is formatted (always with tabs).
                            RegionRule::Preserve => {
                                keeps_comment_text = !tabs && !ctx.gap_indentation_has_tab(*owner_tok);
                                orig_cols[line]
                            }
                            // `#endregion` takes the indentation of its `#region`'s position
                            // when Roslyn reformats its trivia, i.e. (`CodeShapeAnalyzer`)
                            // when it is not at the base indentation of its own position.
                            RegionRule::MatchRegion(region_owner) => {
                                let default = base_at(*owner_tok);
                                if orig_cols[line] == default
                                    && !rewritten
                                    && !tabs
                                    && !ctx.gap_indentation_has_tab(*owner_tok)
                                {
                                    default
                                } else {
                                    base_at(region_owner)
                                }
                            }
                            RegionRule::Default => base_at(*owner_tok),
                            RegionRule::NotRegion => 0,
                        }
                    } else {
                        // `#if`, `#else`, `#elif`, `#endif`, `#pragma`, `#nullable`, `#define`, etc.
                        0
                    }
                } else {
                    let normal = ctx.indent_cols_for_leading_trivia(
                        *owner_tok,
                        &line_target_cols,
                        &mut path_buf,
                        &mut cont_lines_buf,
                    );
                    // Like Roslyn, a `//` comment line right below a trailing `//` comment
                    // continues it and stays aligned with it, unless it is already where a
                    // comment there belongs:
                    //     int index = 0; // first part
                    //                    // second part
                    // (Roslyn's `PreserveLinesWithFollowingPrecedingIndentation`.) The new
                    // column of the comment above is its column shifted with its line.
                    let shifted = |prev: usize, col: usize| {
                        let delta = cont_delta[prev]
                            .unwrap_or_else(|| ctx.own_line_delta(prev, &line_target_cols));
                        (col as isize + delta).max(0) as usize
                    };
                    // The `///` lines of a documentation comment are one trivia: Roslyn puts
                    // the following ones at the column of the first (`FormatDocumentComment`).
                    let doc_col = (trivia.kind == SyntaxKind::XmlDocComment && line > 0)
                        .then(|| match trailing_comment_cols[line - 1] {
                            Some((col, SyntaxKind::XmlDocComment)) => Some(shifted(line - 1, col)),
                            _ => doc_comment_cols[line - 1],
                        })
                        .flatten();
                    doc_comment_cols[line] = doc_col;
                    // Roslyn reformats the trivia when a comment is not at its base
                    // indentation (its own, or `GetBaseIndentation`'s), and always with tabs (`indent_style = tab`, or a tab in
                    // the indentation of one of its lines: no `CodeShapeAnalyzer` shortcut).
                    let reformatted = trivia.kind == SyntaxKind::SingleLineComment
                        && line > 0
                        && (orig_cols[line] != normal
                            // (A token that moves gets its trivia formatted:
                            // `ComplexTrivia.WithIndentation`.)
                            || owner_tok.is_some_and(|owner| {
                                let owner_line =
                                    line_map.line_of(cst.tokens[owner].token.range.start);
                                first_tok_on_line[owner_line] == Some(owner)
                                    && matches!(trailing_comment_cols[line - 1], Some((_, SyntaxKind::SingleLineComment)))
                                    && ctx.indent_cols_of_token(
                                        owner,
                                        &line_target_cols,
                                        &mut path_buf,
                                        &mut cont_lines_buf,
                                    ) != orig_cols[owner_line]
                            })
                            || tabs
                            || ctx.gap_indentation_has_tab(*owner_tok)
                            // (A line of the trivia ending with whitespace: a blank line
                            // holding spaces, or spaces after a token.)
                            || owner_tok.is_some_and(|owner| {
                                original.gap_has_whitespace_before_line_break(owner, cst.tokens.len())
                                    == Some(true)
                            })
                            || owner_tok.is_some_and(|owner| {
                                original.comment_off_base_indentation(
                                    owner,
                                    cst.tokens.len(),
                                    &FormattedColumns {
                                        cst,
                                        line_map: &line_map,
                                        line_target_cols: &line_target_cols,
                                        first_tok_on_line: &first_tok_on_line,
                                        tab_width: options.tab_width,
                                    },
                                ) == Some(true)
                            }));
                    // Roslyn leaves the comments before a continuation token alone when
                    // each one sits at the column its indentation tree gives for its
                    // position (see `indentation_tree`).
                    let analyzer_keeps = orig_cols[line] != normal
                        && matches!(
                            trivia.kind,
                            SyntaxKind::SingleLineComment | SyntaxKind::MultiLineComment
                        )
                        && owner_tok.is_some_and(|owner| {
                            // (A token that moves gets its trivia formatted anyway:
                            // `ComplexTrivia.WithIndentation`.)
                            normal
                                == orig_cols[line_map.line_of(cst.tokens[owner].token.range.start)]
                                && (ctx.continued_construct_start_line(owner).is_some()
                                || ctx.closing_delimiter_stays(owner, &line_target_cols, &mut path_buf, &mut cont_lines_buf))
                                && original.keeps_comments(
                                    owner,
                                    cst.tokens.len(),
                                    &FormattedColumns {
                                        cst,
                                        line_map: &line_map,
                                        line_target_cols: &line_target_cols,
                                        first_tok_on_line: &first_tok_on_line,
                                        tab_width: options.tab_width,
                                    },
                                )
                        });
                    let aligned = if doc_col.is_some() {
                        doc_col
                    } else if reformatted && !analyzer_keeps {
                        let prev = line - 1;
                        if let Some((col, SyntaxKind::SingleLineComment)) = trailing_comment_cols[prev] {
                            Some(shifted(prev, col))
                        } else if orig_cols[prev] == orig_cols[line] || reformatted {
                            aligned_comment_cols[prev]
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    aligned_comment_cols[line] = aligned;
                    // A comment before a continuation token that sits exactly where its
                    // statement or member starts stays there (Roslyn keeps it), unless
                    // Roslyn formats the trivia anyway (`CodeShapeAnalyzer`: always with
                    // tabs, or for a tab in an indentation or whitespace before a line break).
                    // (An anchor candidate the anchor moves gets its trivia formatted at its
                    // new column: `ApplyAnchorIndentation`'s `WithIndentation`.)
                    let at_construct_start = (aligned.is_none() && orig_cols[line] != normal)
                        .then_some(*owner_tok)
                        .flatten()
                        .filter(|&owner| {
                            !((ctx.kr_anchored_brace(owner)
                                || ctx.kr_anchored_clause_keyword(owner)
                                || ctx.kr_anchored_pattern_brace(owner))
                                && normal
                                    != orig_cols[line_map.line_of(cst.tokens[owner].token.range.start)])
                                && !tabs
                                && !ctx.gap_indentation_has_tab(Some(owner))
                                && original.gap_has_whitespace_before_line_break(owner, cst.tokens.len())
                                    != Some(true)
                                // (A comment before a token with a new-line operation goes to
                                // its base indentation, see below.)
                                && !block_statement_line_operation(cst, owner, options)
                        })
                            .and_then(|t| ctx.continued_construct_start_line(t).map(|start| (t, start)))
                            .filter(|&(_, start)| start < line && orig_cols[start] == orig_cols[line])
                            .map(|(owner, start)| {
                                if is_non_continuation_token(cst, owner) {
                                    ctx.line_target(start, &line_target_cols)
                                } else {
                                    // (A continuation token moves by the delta its statement
                                    // has when the anchors apply, and is not moved again when
                                    // the last pass shifts an enclosing lambda body.)
                                    (orig_cols[line] as isize
                                        + ctx.anchor_phase_delta(start, &line_target_cols))
                                    .max(0) as usize
                                }
                            });
                    let kept = aligned.is_none() && at_construct_start.is_none() && analyzer_keeps;
                    if kept {
                        keeps_comment_text = true;
                        orig_cols[line]
                    } else {
                        // A comment group before a token that has a new-line operation
                        // starts at `PreserveLinesWithDefaultIndentation`: the base
                        // indentation of its position, which differs from the token's own
                        // after a nested query (whose alignment block spans the trivia that
                        // follows it), and in a lambda body that the last pass shifts
                        // (`ApplyBaseTokenIndentationChangesFromTo`): the trivia is formatted
                        // after every phase, from the indentation tree over the final token
                        // columns, while the statements were placed from the tree before the
                        // shift and then moved with their base token.
                        aligned.or(at_construct_start).unwrap_or_else(|| {
                            let default = owner_tok
                                .filter(|&owner| {
                                    matches!(
                                        trivia.kind,
                                        SyntaxKind::SingleLineComment | SyntaxKind::MultiLineComment
                                    ) && (query_clause_line_operation(cst, owner)
                                        || block_statement_line_operation(cst, owner, options))
                                })
                                .and_then(|owner| {
                                    original.base_indentation_before(
                                        owner,
                                        cst.tokens.len(),
                                        &FormattedColumns {
                                            cst,
                                            line_map: &line_map,
                                            line_target_cols: &line_target_cols,
                                            first_tok_on_line: &first_tok_on_line,
                                            tab_width: options.tab_width,
                                        },
                                    )
                                });
                            default.unwrap_or(normal)
                        })
                    }
                }
            }
            &LineAnchor::MultilineCommentContinuation {
                open_line,
                orig_open_cols,
                start,
            } => {
                // Roslyn (`CSharpTriviaFormatter.TryFormatMultiLineCommentTrivia`) shifts the
                // continuation lines by the comment's new column minus its existing one, both
                // measured from the formatted end of the token before it: a comment on that
                // token's line keeps its lines; one after the end of another block comment
                // moves with that line.
                cont_delta[line] = Some(match start {
                    CommentStart::AfterToken => 0,
                    CommentStart::FirstOnLine => {
                        line_target_cols[open_line].unwrap_or(orig_open_cols) as isize
                            - orig_open_cols as isize
                    }
                    CommentStart::AfterTrivia => cont_delta[open_line]
                        .unwrap_or_else(|| ctx.own_line_delta(open_line, &line_target_cols)),
                });
                continue;
            }
            LineAnchor::None => continue,
        };

        // A line whose leading whitespace touches a `#pragma warning disable format` region
        // (the first line after `restore` too) keeps its column: the lines Roslyn places
        // relative to it (anchored to it, or in a relative indent block based on one of its
        // tokens) see it there. The contents and `}` of a block opened by a `{` there are
        // indented by nesting levels, from the column it would have had.
        let target_cols = match anchors[line] {
            LineAnchor::Token(tok_idx)
                if tok_idx > 0
                    && suppressed_ranges.iter().any(|&(start, end)| {
                        start < cst.tokens[tok_idx].token.range.start
                            && cst.tokens[tok_idx - 1].token.range.end < end
                    }) =>
            {
                nesting_cols[line].set(Some(target_cols));
                orig_cols[line]
            }
            _ => target_cols,
        };
        line_target_cols[line] = Some(target_cols);
        let keeps_text = match anchors[line] {
            LineAnchor::Token(tok_idx) => {
                let gap = if line > 0
                    && line_map.line_content(line - 1).trim_start().starts_with("///")
                    && !shape_analyzer_formats_gap(cst, tok_idx, &line_map, &line_target_cols, options)
                    && original.gap_has_whitespace_before_line_break(tok_idx, cst.tokens.len())
                        != Some(true)
                {
                    IndentGap::BelowDocComment
                } else if cst.tokens[tok_idx].token.leading_trivia.iter().any(|t| {
                    !matches!(t.kind, SyntaxKind::Whitespace | SyntaxKind::EndOfLine)
                }) {
                    IndentGap::AfterTrivia
                } else {
                    IndentGap::Whitespace
                };
                // In a declaration whose spacing is suppressed, trivia holding a comment or a
                // directive is not formatted at all (`ComplexTrivia.ShouldFormat`) unless the
                // line moves.
                let complex_suppressed = declarations[tok_idx]
                    && complex_gap(cst, tok_idx)
                    && leading_ws_cols(line_map.line_content(line), options.tab_width)
                        == target_cols;
                let keeps = complex_suppressed
                    || keeps_indentation_text(line_map.line_content(line), gap, target_cols, options);
                // When Roslyn leaves this trivia alone (`CodeShapeAnalyzer`), the `///` lines
                // keep their text too: the following ones may be indented with tabs, as long
                // as they reach the column of the first.
                if keeps
                    && gap == IndentGap::BelowDocComment
                    && options.indent_style == IndentStyle::Space
                {
                    let mut above = line;
                    while above > 0
                        && line_map.line_content(above - 1).trim_start().starts_with("///")
                        && matches!(anchors[above - 1], LineAnchor::LeadingTrivia { owner_tok: Some(o), .. } if o == tok_idx)
                    {
                        above -= 1;
                        line_indents[above] = None;
                    }
                }
                keeps
            }
            _ => keeps_comment_text,
        };
        if !keeps_text {
            line_indents[line] = Some(render_indent(target_cols, options));
        }
    }

    // In a declaration whose spacing is suppressed, the comment and directive lines before a
    // token are kept as written when that token's line does not move (`ComplexTrivia`
    // trivia is only rewritten by an operation that changes its token's indentation).
    if declarations.iter().any(|&d| d) {
        for line in 0..num_lines {
            let LineAnchor::LeadingTrivia {
                owner_tok: Some(owner),
                ..
            } = anchors[line]
            else {
                continue;
            };
            if !declarations[owner] || line_indents[line].is_none() {
                continue;
            }
            let owner_line = line_map.line_of(cst.tokens[owner].token.range.start);
            if first_tok_on_line[owner_line] == Some(owner)
                && line_target_cols[owner_line].is_some_and(|target| {
                    target == leading_ws_cols(line_map.line_content(owner_line), options.tab_width)
                })
            {
                line_indents[line] = None;
            }
        }
    }

    // The pair before the `}` of a frozen initializer touches the edge of its suppressed
    // span, so it is not suppressed: when that `}` moves, Roslyn rewrites the trivia before
    // it (`ComplexTrivia.WithIndentation`), putting its comments and regions at the base
    // indentation of their position (the initializer's contents) and other directives at
    // column 0.
    let mut reformatted_closes: Vec<usize> = Vec::new();
    for &(_, close) in frozen.outer_ranges() {
        if cst.tokens[close].token.kind != SyntaxKind::CloseBrace || close == 0 {
            continue;
        }
        let close_line = line_map.line_of(cst.tokens[close].token.range.start);
        if first_tok_on_line[close_line] != Some(close)
            || !line_target_cols[close_line].is_some_and(|target| {
                target != leading_ws_cols(line_map.line_content(close_line), options.tab_width)
            })
        {
            continue;
        }
        let first = line_map.line_of(cst.tokens[close - 1].token.range.end) + 1;
        let trivia_lines: Vec<(usize, &SyntaxTrivia)> = (first..close_line)
            .filter_map(|line| match anchors[line] {
                LineAnchor::LeadingTrivia {
                    trivia,
                    owner_tok: Some(owner),
                } if owner == close => Some((line, trivia)),
                _ => None,
            })
            .collect();
        // (Only plain comments and directives: a multi-line or documentation comment, or a
        // disabled branch, is left as it is.)
        if trivia_lines.is_empty()
            || (first..close_line).any(|line| {
                protected_lines[line]
                    || matches!(anchors[line], LineAnchor::MultilineCommentContinuation { .. })
            })
            || trivia_lines.iter().any(|(_, t)| {
                !matches!(
                    t.kind,
                    SyntaxKind::SingleLineComment
                        | SyntaxKind::MultiLineComment
                        | SyntaxKind::PreprocessorDirective
                )
            })
        {
            continue;
        }
        let columns = FormattedColumns {
            cst,
            line_map: &line_map,
            line_target_cols: &line_target_cols,
            first_tok_on_line: &first_tok_on_line,
            tab_width: options.tab_width,
        };
        let base_before =
            |tok: usize| original.base_indentation_before(tok, cst.tokens.len(), &columns);
        let mut targets = Vec::with_capacity(trivia_lines.len());
        for &(line, trivia) in &trivia_lines {
            let cols = match directive_keyword(trivia) {
                Some("region" | "endregion") => {
                    match regions
                        .get_or_insert_with(|| RegionRules::build(cst, parse, options))
                        .rule(trivia.range.start)
                    {
                        RegionRule::Preserve => None,
                        RegionRule::NotRegion => Some(0),
                        RegionRule::MatchRegion(owner) => base_before(owner.unwrap_or(close)),
                        RegionRule::Default => base_before(close),
                    }
                }
                Some(_) => Some(0),
                None => base_before(close),
            };
            targets.push((line, cols));
        }
        if targets.iter().any(|(_, cols)| cols.is_none()) {
            continue;
        }
        for (line, cols) in targets {
            let cols = cols.unwrap_or(0);
            line_target_cols[line] = Some(cols);
            line_indents[line] = Some(render_indent(cols, options));
        }
        reformatted_closes.push(close);
    }

    // The pairs at the edges of a multi-line collection expression (after `[`, before `]`)
    // are not suppressed either (`is_collection_expression_edge`): when the edge token moves
    // with its anchor, Roslyn rewrites the complex trivia before it
    // (`ComplexTrivia.WithIndentation`), which drops the whitespace before each line break
    // in it (after the token before, after a comment) and empties whitespace-only lines.
    let mut strip_trailing = vec![false; num_lines];
    for idx in 1..cst.tokens.len() {
        if !frozen.is_collection_expression_edge(cst, idx) || !complex_gap(cst, idx) {
            continue;
        }
        let owner_line = line_map.line_of(cst.tokens[idx].token.range.start);
        if first_tok_on_line[owner_line] != Some(idx)
            || !line_target_cols[owner_line].is_some_and(|target| {
                target != leading_ws_cols(line_map.line_content(owner_line), options.tab_width)
            })
        {
            continue;
        }
        let trivia: Vec<&SyntaxTrivia> = cst.tokens[idx - 1]
            .token
            .trailing_trivia
            .iter()
            .chain(&cst.tokens[idx].token.leading_trivia)
            .collect();
        for pair in trivia.windows(2) {
            if pair[0].kind == SyntaxKind::Whitespace && pair[1].kind == SyntaxKind::EndOfLine {
                strip_trailing[line_map.line_of(pair[0].range.start)] = true;
            }
        }
        reformatted_closes.push(idx);
    }

    // A comment right below a `///` documentation comment shares its line with it for
    // `CodeShapeAnalyzer`: the documentation comment's last line break belongs to it, not to
    // an end-of-line trivia, so the comment is checked against the `///` line's indentation.
    // When nothing else in the trivia asks for formatting, Roslyn leaves the comment where it
    // is, even at column 0. With tabs the trivia is always formatted, and so it is when its
    // token moves (`ComplexTrivia.WithIndentation`).
    if !tabs {
        for line in 1..num_lines {
            let LineAnchor::LeadingTrivia {
                trivia,
                owner_tok: Some(owner),
            } = anchors[line]
            else {
                continue;
            };
            if !matches!(trivia.kind, SyntaxKind::SingleLineComment | SyntaxKind::MultiLineComment)
                || line_indents[line].is_none()
                || !matches!(anchors[line - 1], LineAnchor::LeadingTrivia { trivia: above, owner_tok: Some(o) }
                    if o == owner && above.kind == SyntaxKind::XmlDocComment)
            {
                continue;
            }
            let owner_line = line_map.line_of(cst.tokens[owner].token.range.start);
            if first_tok_on_line[owner_line] == Some(owner)
                && line_target_cols[owner_line].is_some_and(|target| {
                    target == leading_ws_cols(line_map.line_content(owner_line), options.tab_width)
                })
                // (Before a token that continues its construct, `GetBaseIndentation` is not
                // the token's column: left to the rules above.)
                && ctx.continued_construct_start_line(owner).is_none()
                && !ctx.gap_indentation_has_tab(Some(owner))
                && original.gap_has_whitespace_before_line_break(owner, cst.tokens.len()) != Some(true)
                && !shape_analyzer_formats_gap(cst, owner, &line_map, &line_target_cols, options)
            {
                line_indents[line] = None;
                // The lines of a block comment stay with it.
                for next in line + 1..num_lines {
                    match anchors[next] {
                        LineAnchor::MultilineCommentContinuation { open_line, .. } if open_line == line => {
                            cont_delta[next] = Some(0);
                        }
                        _ => break,
                    }
                }
            }
        }
    }

    // Lines of the complex trivia (holding a comment or a directive) before a token of a
    // frozen initializer or of a parameter with multi-line attributes, and before a token of
    // a declaration whose spacing is suppressed when that token's line does not move: Roslyn
    // leaves such trivia alone (`ComplexTrivia.ShouldFormat`), whitespace-only lines
    // included.
    let frozen_comment_lines = (!frozen.is_empty()
        || !parameters.is_empty()
        || declarations.iter().any(|&d| d))
    .then(|| {
        let mut lines = vec![false; num_lines];
        for idx in 1..cst.tokens.len() {
            let token = cst.tokens[idx].token;
            // (Any trivia but whitespace and line breaks makes it complex: a comment, a
            // directive, disabled text.)
            let complex = complex_gap(cst, idx);
            let declaration_kept = declarations.get(idx) == Some(&true) && complex && {
                let owner_line = line_map.line_of(token.range.start);
                first_tok_on_line[owner_line] == Some(idx)
                    && line_target_cols[owner_line].is_some_and(|target| {
                        target == leading_ws_cols(line_map.line_content(owner_line), options.tab_width)
                    })
            };
            // (A collection expression's suppression starts at its `[`: not the gap before it.)
            if (complex
                && frozen.freezes_gap_before(idx)
                && !frozen.is_collection_expression_open(cst, idx)
                && !reformatted_closes.contains(&idx))
                || (complex && parameters.suppresses_gap_before(idx))
                || declaration_kept
            {
                let first = line_map.line_of(cst.tokens[idx - 1].token.range.end);
                let last = line_map.line_of(token.range.start);
                for slot in &mut lines[first..=last] {
                    *slot = true;
                }
            }
        }
        lines
    });

    // A `,` missing between two arguments or parameters at the start of a line (the token
    // before it ends its line) is the first token of that line for Roslyn: no rule gives it
    // a line operation, so its anchor moves it (`AnchorOperationCandidate`) and writes the
    // anchor's delta as indentation in front of it, before the next token's leading trivia.
    // `missing_comma_lines[line]` is that indentation, for the line the missing `,` starts
    // (only when it moves right; a negative indentation writes nothing; and only after plain
    // whitespace). The next token's
    // leading trivia follows it as written when it holds a line break or a comment there;
    // when it is plain whitespace, the token's own line operation writes the line break the
    // gap needs in front of its new indentation: a blank line holding the `,`'s indentation.
    let mut missing_comma_lines: Vec<Option<(usize, String)>> = vec![None; num_lines];
    for idx in 1..cst.tokens.len() {
        if !missing.list_comma_before(idx) {
            continue;
        }
        let token = cst.tokens[idx].token;
        let prev = cst.tokens[idx - 1].token;
        // (Only after plain whitespace: when the token before ends its line with a comment,
        // the complex trivia there writes no indentation in front of the missing token.)
        if !prev.trailing_trivia.last().is_some_and(|t| t.kind == SyntaxKind::EndOfLine)
            || !prev
                .trailing_trivia
                .iter()
                .all(|t| matches!(t.kind, SyntaxKind::Whitespace | SyntaxKind::EndOfLine))
        {
            continue;
        }
        let Some(anchor_line) = ctx.anchor_line(idx) else {
            continue;
        };
        let comma_line = line_map.line_of(prev.range.end) + 1;
        let token_line = line_map.line_of(token.range.start);
        if comma_line >= num_lines || protected_lines[comma_line] {
            continue;
        }
        let delta = ctx.anchor_phase_delta(anchor_line, &line_target_cols);
        let plain_gap = comma_line == token_line
            && token.leading_trivia.iter().all(|t| t.kind == SyntaxKind::Whitespace);
        if delta > 0 && !plain_gap {
            missing_comma_lines[comma_line] = Some((idx, render_indent(delta as usize, options)));
        } else if plain_gap && !token.leading_trivia.is_empty() {
            missing_comma_lines[comma_line] =
                Some((idx, render_indent(delta.max(0) as usize, options)));
        }
    }

    // 4. Rebuild output line by line.
    let mut out = String::with_capacity(source.len());
    for line in 0..num_lines {
        let content = line_map.line_content(line);
        let eol = line_map.line_eol(line);

        if protected_lines[line] {
            match &line_indents[line] {
                Some(indent) if hole_lines[line].is_some() => {
                    out.push_str(indent);
                    out.push_str(content.trim_start_matches(csfmt_syntax::is_horizontal_whitespace));
                }
                _ => out.push_str(content),
            }
            out.push_str(eol);
            continue;
        }

        if let Some((tok, indent)) = &missing_comma_lines[line]
            && !matches!(anchors[line], LineAnchor::Token(t) if t == *tok)
        {
            // The line the missing `,` starts holds the next token's leading trivia (or a
            // comment before it): the `,`'s indentation, then the line as written.
            out.push_str(indent);
            out.push_str(content);
            out.push_str(eol);
            continue;
        }

        if is_blank(content) {
            // Whitespace-only lines inside a `/* */` comment are comment text: kept. So are
            // those of complex trivia where Roslyn suppresses spacing (`frozen_comment_lines`):
            // it leaves such trivia alone (`ComplexTrivia.ShouldFormat`).
            // When the comment moves, Roslyn (`ReindentStartOfXmlDocumentationComment`)
            // empties them.
            let comment_stays = match anchors[line] {
                LineAnchor::MultilineCommentContinuation { open_line, orig_open_cols, .. } => {
                    // (Every line of a comment has the delta of its other lines.)
                    (line..num_lines)
                        .take_while(|&l| matches!(anchors[l], LineAnchor::MultilineCommentContinuation { open_line: o, .. } if o == open_line))
                        .find_map(|l| cont_delta[l])
                        .unwrap_or_else(|| {
                        line_target_cols[open_line].unwrap_or(orig_open_cols) as isize
                            - orig_open_cols as isize
                    }) == 0
                }
                _ => false,
            };
            if comment_stays
                || frozen_comment_lines.as_ref().is_some_and(|lines| lines[line])
            {
                out.push_str(content);
            }
            // Blank line: emit empty content (trailing whitespace on blank lines removed).
            out.push_str(eol);
            continue;
        }

        if let LineAnchor::MultilineCommentContinuation {
            open_line,
            orig_open_cols,
            ..
        } = anchors[line]
        {
            // Like Roslyn, continuation lines of a `/* ... */` comment keep their exact
            // text when the comment does not move; otherwise every line is shifted by the
            // same column delta (re-rendered with the configured indent style).
            let delta = cont_delta[line].unwrap_or_else(|| {
                line_target_cols[open_line].unwrap_or(orig_open_cols) as isize
                    - orig_open_cols as isize
            });
            if delta == 0 {
                out.push_str(content);
                out.push_str(eol);
                continue;
            }
            let orig_line_cols = orig_cols[line];
            let new_cols = (orig_line_cols as isize + delta).max(0) as usize;
            let body = content.trim_start_matches(csfmt_syntax::is_horizontal_whitespace);
            out.push_str(&render_indent(new_cols, options));
            out.push_str(body);
            out.push_str(eol);
            continue;
        }

        if let Some(ref target_indent) = line_indents[line] {
            let body = content.trim_start_matches(csfmt_syntax::is_horizontal_whitespace);
            // A missing token at the end of the line above sits after that line's break, in
            // the gap before this token, which then holds no line break. When Roslyn rewrites
            // the indentation there (indented with tabs while it uses spaces, or the other
            // way), it writes the line break the gap needs in front of it: a blank line.
            if let LineAnchor::Token(tok) = anchors[line]
                && line > 0
                && missing.before(tok)
                && !cst.tokens[tok]
                    .token
                    .leading_trivia
                    .iter()
                    .any(|t| t.kind == SyntaxKind::EndOfLine)
                && !cst.tokens[tok].token.leading_trivia.is_empty()
                && target_indent.as_str() != &content[..content.len() - body.len()]
            {
                // (After a missing `,` between arguments, the blank line holds the `,`'s
                // indentation.)
                if let Some((t, indent)) = &missing_comma_lines[line]
                    && *t == tok
                {
                    out.push_str(indent);
                }
                out.push_str(line_map.line_eol(line - 1));
            }
            out.push_str(target_indent);
            out.push_str(strip_end(body, strip_trailing[line]));
        } else {
            out.push_str(strip_end(content, strip_trailing[line]));
        }
        out.push_str(eol);
    }

    out
}

/// How Roslyn's trivia formatter (`CSharpTriviaFormatter.GetLineColumnRuleBetween`)
/// indents a `#region` or `#endregion` directive.
#[derive(Clone, Copy)]
enum RegionRule {
    /// Inside a disabled conditional branch: the existing indentation is kept.
    Preserve,
    /// An `#endregion` whose `#region` is owned by this token (`None`: the end of file):
    /// the base indentation at the `#region`.
    MatchRegion(Option<usize>),
    /// The base indentation at the directive.
    Default,
    /// A bad `#endregion` (it closes no `#region`): column 0 like other directives.
    NotRegion,
}

/// The keyword of a preprocessor directive trivia (`region` for `#  region X`).
fn directive_keyword(t: &SyntaxTrivia) -> Option<&str> {
    if t.kind != SyntaxKind::PreprocessorDirective {
        return None;
    }
    let body = t.text.trim_start().trim_start_matches('#').trim_start();
    let end = body.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(body.len());
    Some(&body[..end])
}

/// The [`RegionRule`] of every `#region` / `#endregion` directive, by start offset.
struct RegionRules {
    rules: std::collections::HashMap<usize, RegionRule>,
}

impl RegionRules {
    fn build(cst: &CstIndex<'_>, parse: &Parse, options: &FormatOptions) -> Self {
        // Every trivia in document order, with the token owning it (`None`: end of file).
        let all = cst
            .tokens
            .iter()
            .enumerate()
            .flat_map(|(idx, entry)| {
                let token = entry.token;
                token.leading_trivia.iter().chain(&token.trailing_trivia).map(move |t| (t, Some(idx)))
            })
            .chain(cst.eof.into_iter().flat_map(|eof| eof.leading_trivia.iter().map(|t| (t, None))));
        let branches = parse.branch_directives();
        let mut rules = std::collections::HashMap::new();
        let mut open: Vec<Option<usize>> = Vec::new();
        // Whether a region directive here is in a disabled region. Roslyn walks back over the
        // previous trivia: disabled text, or a branch that is not taken, means it is; an
        // `#endif` (or a taken branch) ends the search. Bad directives are neither. So the
        // last of those trivia decides.
        let mut preserve = false;
        for (trivia, owner) in all {
            if trivia.kind == SyntaxKind::DisabledText {
                preserve = true;
                continue;
            }
            let start = trivia.range.start;
            let bad = || branches.bad.binary_search(&start).is_ok();
            let rule = match directive_keyword(trivia) {
                Some("endregion") if bad() => {
                    rules.insert(start, RegionRule::NotRegion);
                    continue;
                }
                Some("region") => {
                    open.push(owner);
                    RegionRule::Default
                }
                Some("endregion") => match open.pop() {
                    Some(region_owner) => RegionRule::MatchRegion(region_owner),
                    None => RegionRule::Default,
                },
                Some("endif" | "elif" | "else") if bad() => continue,
                Some("endif") => {
                    preserve = false;
                    continue;
                }
                Some("if" | "elif" | "else") => {
                    preserve = options.preprocessor_symbols.is_some()
                        && branches.taken.binary_search(&start).is_err();
                    continue;
                }
                _ => continue,
            };
            rules.insert(start, if preserve { RegionRule::Preserve } else { rule });
        }
        Self { rules }
    }

    fn rule(&self, start: usize) -> RegionRule {
        self.rules.get(&start).copied().unwrap_or(RegionRule::Default)
    }
}

/// Where a multi-line `/* */` comment starts, which decides how its continuation lines move.
#[derive(Clone, Copy)]
enum CommentStart {
    /// First on its line.
    FirstOnLine,
    /// On the line of the token before it.
    AfterToken,
    /// After other trivia (the end of another block comment) on a later line.
    AfterTrivia,
}

struct IndentCtx<'a, 'o> {
    cst: &'a CstIndex<'a>,
    line_map: &'a LineMap<'a>,
    orig_cols: &'a [usize],
    first_tok_on_line: &'a [Option<usize>],
    options: &'a FormatOptions,
    unit_cols: usize,
    pattern_braces: &'a PatternBraces,
    original: &'a OriginalLayout<'o>,
    /// Set while placing comment lines: Roslyn formats trivia after every token has moved,
    /// from the indent blocks over the tokens' final columns, so the shift of an outer lambda
    /// body (`lambda_brace_line_cols`) does not apply to them.
    for_trivia: std::cell::Cell<bool>,
    /// Set while placing a line that starts inside a declaration whose spacing
    /// `csharp_space_around_declaration_statements = ignore` suppresses: Roslyn applies no
    /// anchor or base token delta there (`ApplyAnchorIndentation` and
    /// `ApplyIndentationDeltaFromTo` skip suppressed pairs), so lines move only by their own
    /// line operations.
    suppress_deltas: std::cell::Cell<bool>,
    /// Per token, whether the pair before it is in such a suppressed declaration.
    declaration_pairs: &'a [bool],
    /// For a line that keeps its column because it touches a `#pragma warning disable
    /// format` region, the column it would have had (see `nesting_target`).
    nesting_cols: &'a [std::cell::Cell<Option<usize>>],
}

impl<'a> IndentCtx<'a, '_> {
    /// Whether `csharp_indent_braces` indents the braces of the brace container `node_id`:
    /// `IndentUserSettingsFormattingRule` skips the block of a lambda (not of an anonymous
    /// method), whose braces stay where its statement puts them.
    fn braces_indented(&self, node_id: usize) -> bool {
        self.options.indent_braces && !is_lambda_body_block(self.cst, node_id)
    }

    /// Whether `node_id` is the block of an anonymous method whose braces
    /// `csharp_indent_braces` indents. Its `{` keeps the place its line operation gives it
    /// (none when already on its own line), and its contents and `}` are relative to it.
    fn anonymous_method_braces_indented(&self, node_id: usize) -> bool {
        self.braces_indented(node_id)
            && self.cst.nodes[node_id].kind == SyntaxKind::Block
            && self.cst.parent_kind(node_id) == Some(SyntaxKind::LambdaExpression)
    }

    /// Whether `open` is the `{` of a block, type, accessor list or `switch` that a
    /// `csharp_new_line_before_open_brace` value leaves on the line before, but that stays on
    /// its own line (after a comment or a directive): `NewLineUserSettingFormattingRule`
    /// gives it no line operation, so Roslyn only moves it with its anchor
    /// (`AnchorOperationCandidate`) and indents the block's contents and `}` from the
    /// enclosing block.
    fn kr_anchored_brace(&self, open: usize) -> bool {
        let cst = self.cst;
        let node = cst.tokens[open].parent;
        let kind = cst.nodes[node].kind;
        let governed = match kind {
            SyntaxKind::Block => {
                !is_lambda_body_block(cst, node)
                    && cst.parent_kind(node) != Some(SyntaxKind::LambdaExpression)
            }
            SyntaxKind::SwitchStatement | SyntaxKind::AccessorList => true,
            _ => {
                kind.is_type_declaration()
                    || matches!(
                        kind,
                        SyntaxKind::NamespaceDeclaration | SyntaxKind::ExtensionDeclaration
                    )
            }
        };
        governed
            && cst.brace_pair(node).is_some_and(|(o, _)| o == open)
            && crate::newlines::brace_newline_setting(cst, node, self.options) == Some(false)
            && self.starts_line_now_and_before(open)
    }

    /// Whether `tok`, inside a declaration whose spacing
    /// `csharp_space_around_declaration_statements = ignore` suppresses, starts a line that a
    /// `csharp_new_line_before_*` option would join to the one before:
    /// `NewLineUserSettingFormattingRule` gives the pair only a space operation, which the
    /// suppression skips, and no line operation, so nothing places the token and it keeps
    /// its column (anchors skip suppressed pairs too).
    fn unjoined_in_declaration(&self, tok: usize) -> bool {
        let cst = self.cst;
        let node = cst.tokens[tok].parent;
        let line = self.line_map.line_of(cst.tokens[tok].token.range.start);
        // (The original layout is unknown when the spacing pass split a token, `?[` into
        // `? [`; no pass moves such a token to its own line.)
        self.first_tok_on_line[line] == Some(tok)
            && self.original.starts_line(tok, cst.tokens.len()) != Some(false)
            && (self.kr_anchored_clause_keyword(tok)
                || self.kr_anchored_pattern_brace(tok)
                || (cst.tokens[tok].token.kind == SyntaxKind::OpenBrace
                    && cst.brace_pair(node).is_some_and(|(open, _)| open == tok)
                    && crate::newlines::brace_newline_setting(cst, node, self.options) == Some(false)))
    }

    /// Whether `tok` is an `else`, `catch` or `finally` after a `}` that
    /// `csharp_new_line_before_*` leaves on the line of that `}`, but that stays on its own
    /// line (after a comment or a directive): it has no line operation either.
    fn kr_anchored_clause_keyword(&self, tok: usize) -> bool {
        let cst = self.cst;
        let token = cst.tokens[tok].token;
        let clause = cst.tokens[tok].parent;
        let options = self.options;
        let joined = match cst.nodes[clause].kind {
            SyntaxKind::ElseClause => {
                token.is_keyword("else")
                    && !options.new_line_before_else
                    && crate::newlines::close_brace_belongs_to_if(cst, clause)
            }
            SyntaxKind::CatchClause => token.is_keyword("catch") && !options.new_line_before_catch,
            SyntaxKind::FinallyClause => {
                token.is_keyword("finally") && !options.new_line_before_finally
            }
            _ => false,
        };
        joined
            && cst.nodes[clause].first_tok == tok
            && tok > 0
            && cst.tokens[tok - 1].token.kind == SyntaxKind::CloseBrace
            && self.starts_line_now_and_before(tok)
    }

    /// Whether `open` is a property pattern's `{` on its own line (a switch expression arm's
    /// first token, or kept there by a comment) with `object_collection_array_initializers`
    /// off: `NewLineUserSettingFormattingRule` gives it no line operation either, so it
    /// moves with its anchor only (`csharp_indent_braces` does not indent it).
    fn kr_anchored_pattern_brace(&self, open: usize) -> bool {
        !self.options.new_line_before_open_brace.object_collection_array_initializers
            && self.pattern_braces.innermost(open).is_some_and(|(o, _)| o == open)
            && self.starts_line_now_and_before(open)
    }

    fn starts_line_now_and_before(&self, tok: usize) -> bool {
        let line = self.line_map.line_of(self.cst.tokens[tok].token.range.start);
        self.first_tok_on_line[line] == Some(tok)
            && self.original.starts_line(tok, self.cst.tokens.len()) == Some(true)
    }

    /// The anchor token of the smallest of Roslyn's anchor operations
    /// (`AnchorIndentationFormattingRule`) holding `tok`: each starts after its anchor token.
    /// The block of an `else`, `catch`, `finally` or switch section is anchored to its
    /// clause's first token; a statement, member, accessor, lambda or switch expression arm
    /// to its own first token.
    fn anchor_token(&self, tok: usize) -> Option<usize> {
        let cst = self.cst;
        let mut node = Some(cst.tokens[tok].parent);
        while let Some(id) = node {
            let n = &cst.nodes[id];
            let anchors = matches!(
                n.kind,
                SyntaxKind::LambdaExpression
                    | SyntaxKind::SwitchExpressionArm
                    | SyntaxKind::AccessorDeclaration
            ) || n.kind.is_statement() && n.kind != SyntaxKind::Block
                || n.kind.is_member_declaration()
                || n.kind == SyntaxKind::NamespaceDeclaration
                || (n.kind == SyntaxKind::Block
                    && n.parent.is_some_and(|p| {
                        matches!(
                            cst.nodes[p].kind,
                            SyntaxKind::ElseClause
                                | SyntaxKind::CatchClause
                                | SyntaxKind::FinallyClause
                                | SyntaxKind::SwitchSection
                        )
                    }));
            if anchors {
                let first = if n.kind == SyntaxKind::Block {
                    cst.nodes[n.parent?].first_tok
                } else {
                    n.first_tok
                };
                if first < tok {
                    return Some(first);
                }
            }
            node = n.parent;
        }
        None
    }

    /// For an anchor candidate `tok` (a token starting a line with no line operation): its
    /// original column plus the column change of the first token of its anchor's original
    /// line (`ApplyAnchorIndentation`, `GetAnchorDeltaFromOriginalColumn`).
    fn anchored_cols(&self, tok: usize, computed: &[Option<usize>]) -> Option<usize> {
        let count = self.cst.tokens.len();
        let own = self.original.column(tok, count)?;
        let Some(anchor) = self.anchor_token(tok) else {
            return Some(own);
        };
        let base = self.original.first_token_of_line(anchor, count)?;
        let base_line = self.line_map.line_of(self.cst.tokens[base].token.range.start);
        if base_line >= self.line_map.line_of(self.cst.tokens[tok].token.range.start) {
            return None;
        }
        let mut delta = self.original_line_start_delta(base, computed)?;
        // (By the delta the anchor's line has in the anchor phase: an outer lambda body
        // shifts that line in the last pass, but not this token, already moved then. When
        // the anchor did not move, the token is not recorded and takes the shift too.)
        if self.first_tok_on_line[base_line] == Some(base) {
            let anchored = delta - self.late_line_shift(base_line, computed);
            if anchored != 0 {
                delta = anchored;
            }
        }
        Some((own as isize + delta).max(0) as usize)
    }

    /// How far `base`, the first token of a line before formatting, moves: its formatted
    /// column minus its original one (`GetAnchorDeltaFromOriginalColumn`), also when the
    /// newline pass joined it to the end of another line.
    fn original_line_start_delta(&self, base: usize, computed: &[Option<usize>]) -> Option<isize> {
        let base_line = self.line_map.line_of(self.cst.tokens[base].token.range.start);
        let new_col = if self.first_tok_on_line[base_line] == Some(base) {
            self.line_target(base_line, computed) as isize
        } else {
            // (Where the line's first token goes, plus the distance to `base` on it.)
            let content = self.line_map.line_content(base_line);
            let offset = self.cst.tokens[base].token.range.start - self.line_map.starts[base_line];
            let indent = content.len()
                - content.trim_start_matches(csfmt_syntax::is_horizontal_whitespace).len();
            let current = visual_col_at(content, offset, self.options.tab_width);
            let current_indent = visual_col_at(content, indent, self.options.tab_width);
            (self.line_target(base_line, computed) + current.saturating_sub(current_indent))
                as isize
        };
        Some(new_col - self.original.column(base, self.cst.tokens.len())? as isize)
    }

    /// The delta of the anchor of a statement or switch expression arm continued by `tok`
    /// whose original line began with a token the newline pass joined to the end of another
    /// line (`{ a = 1; b = c\n    ? d : e; }` after `if (x)` with `{` moved up, or an arm
    /// pulled onto `switch {`): Roslyn's anchor moves with that token's column.
    fn joined_anchor_delta(
        &self,
        tok: usize,
        stmt_line: usize,
        computed: &[Option<usize>],
    ) -> Option<isize> {
        let count = self.cst.tokens.len();
        let anchor = self.anchor_token(tok)?;
        let anchor_line = self.line_map.line_of(self.cst.tokens[anchor].token.range.start);
        if anchor_line != stmt_line {
            return None;
        }
        let base = self.original.first_token_of_line(anchor, count)?;
        let base_line = self.line_map.line_of(self.cst.tokens[base].token.range.start);
        // (A joined `else`, `catch` or `finally` already shifted its clause's lines in the
        // newline pass.)
        let clause_keyword = ["else", "catch", "finally"]
            .iter()
            .any(|k| self.cst.tokens[base].token.is_keyword(k));
        if clause_keyword
            || self.first_tok_on_line[base_line] == Some(base)
            || self.original.starts_line(base, count) != Some(true)
            || base_line >= self.line_map.line_of(self.cst.tokens[tok].token.range.start)
        {
            return None;
        }
        self.original_line_start_delta(base, computed)
    }

    /// For a line continuing the header of an `else`, `catch` or `finally` clause whose
    /// keyword started a line before formatting and was joined to the `}` before it: the
    /// delta that keeps the line where Roslyn's anchor puts it. The clause is anchored to its
    /// keyword (`AnchorIndentationFormattingRule`: a catch block from `catch`, the `if` of an
    /// `else if` on the keyword's line), so the line moves by the keyword's column change from
    /// the original text. (The newline pass shifted it by the column the keyword gets after
    /// the `}`, which is wrong when that `}` is itself moved to a new line: `+ d; }`.)
    fn joined_clause_header_delta(
        &self,
        tok: usize,
        path: &[usize],
        computed: &[Option<usize>],
    ) -> Option<isize> {
        let cst = self.cst;
        let count = cst.tokens.len();
        let pos = path.iter().rposition(|&id| {
            matches!(
                cst.nodes[id].kind,
                SyntaxKind::ElseClause | SyntaxKind::CatchClause | SyntaxKind::FinallyClause
            )
        })?;
        let clause = path[pos];
        let keyword = cst.nodes[clause].first_tok;
        if tok <= keyword
            || cst.tokens[keyword - 1].token.kind != SyntaxKind::CloseBrace
            || self.original.starts_line(keyword, count) != Some(true)
            || self.original.starts_line(tok, count) != Some(true)
            || self.original.starts_line(keyword - 1, count) != Some(false)
        {
            return None;
        }
        let keyword_line = self.line_map.line_of(cst.tokens[keyword].token.range.start);
        if self.first_tok_on_line[keyword_line] == Some(keyword) {
            return None;
        }
        // (Only the header: no block or other construct with its own lines between. An
        // expression lambda's anchor is on a line of the header, which moves the same way.)
        if path[pos + 1..].iter().any(|&id| {
            let k = cst.nodes[id].kind;
            k == SyntaxKind::Block
                || k == SyntaxKind::SwitchExpression
                || k == SyntaxKind::InitializerExpression
                || k == SyntaxKind::AnonymousObjectCreationExpression
                || (k.is_statement() && cst.nodes[id].first_tok != keyword + 1)
        }) {
            return None;
        }
        let keyword_delta = self.original_line_start_delta(keyword, computed)?;
        let tok_line = self.line_map.line_of(cst.tokens[tok].token.range.start);
        let shifted = self.orig_cols[tok_line] as isize - self.original.column(tok, count)? as isize;
        Some(keyword_delta - shifted)
    }

    /// The line a line belongs to for Roslyn's "first token on the line": a line that begins
    /// inside a multi-line string belongs to the line where that string starts.
    fn string_owner_line(&self, mut line: usize) -> usize {
        let cst = self.cst;
        while let Some(first) = self.first_tok_on_line[line]
            && first > 0
            && cst.tokens[first - 1].token.range.end > self.line_map.starts[line]
        {
            let owner = self.line_map.line_of(cst.tokens[first - 1].token.range.start);
            if owner >= line {
                break;
            }
            line = owner;
        }
        line
    }

    /// The base token of the alignment block (`AddAlignmentBlockOperation`) of an object
    /// creation's, `with` expression's or anonymous type's initializer braces: the first token
    /// of the expression (`new`).
    fn initializer_alignment_base(&self, node_id: usize) -> Option<usize> {
        let cst = self.cst;
        // (Collection initializers keep their contents in more cases: not handled here.)
        if cst.nodes[node_id].kind != SyntaxKind::InitializerExpression
            || is_collection_initializer(cst, node_id)
        {
            return None;
        }
        let parent = cst.nodes[node_id].parent?;
        matches!(
            cst.nodes[parent].kind,
            SyntaxKind::ObjectCreationExpression
                | SyntaxKind::AnonymousObjectCreationExpression
                | SyntaxKind::WithExpression
        )
        .then(|| cst.nodes[parent].first_tok)
    }

    fn line_target(&self, line: usize, computed: &[Option<usize>]) -> usize {
        computed[line].unwrap_or(self.orig_cols[line])
    }

    /// The column of the `{` line from which csfmt places a block's contents and `}` that
    /// Roslyn indents by nesting levels (indent blocks without a base token) rather than from
    /// a token's column: a `{` kept in place by a `#pragma warning disable format` region
    /// counts at the column it would have had.
    fn nesting_target(&self, line: usize, computed: &[Option<usize>]) -> usize {
        self.nesting_cols[line]
            .get()
            .unwrap_or_else(|| self.line_target(line, computed))
    }


    /// Whether `tok` is a `)` or `]` that starts its line and keeps its column: Roslyn then
    /// has nothing to change in the trivia before it but what `CodeShapeAnalyzer` flags.
    fn closing_delimiter_stays(
        &self,
        tok: usize,
        computed: &[Option<usize>],
        path_buf: &mut Vec<usize>,
        cont_lines_buf: &mut Vec<usize>,
    ) -> bool {
        let token = self.cst.tokens[tok].token;
        if !matches!(token.kind, SyntaxKind::CloseParen | SyntaxKind::CloseBracket) {
            return false;
        }
        let line = self.line_map.line_of(token.range.start);
        self.first_tok_on_line[line] == Some(tok)
            && self.indent_cols_of_token(tok, computed, path_buf, cont_lines_buf) == self.orig_cols[line]
    }

    /// Whether a line of the trivia before `owner_tok` (from the line of the token before
    /// it) is indented with a tab.
    fn gap_indentation_has_tab(&self, owner_tok: Option<usize>) -> bool {
        let end = owner_tok.map_or(self.line_map.line_count(), |t| {
            self.line_map.line_of(self.cst.tokens[t].token.range.start) + 1
        });
        let start = owner_tok
            .unwrap_or(self.cst.tokens.len())
            .checked_sub(1)
            .map_or(0, |p| self.line_map.line_of(self.cst.tokens[p].token.range.end) + 1);
        (start..end).any(|l| {
            let content = self.line_map.line_content(l);
            content[..content.len() - content.trim_start().len()].contains('\t')
        })
    }

    /// The delta of the anchor whose base token starts `line`, for the lines anchored to it:
    /// `FormattingContext.AddAnchorIndentationOperation` takes the first token of the base
    /// token's line in the original text, so when the newline pass broke the line before
    /// that token, the anchored lines move with the first token of its original line (when
    /// that token still starts a line), not with the new line.
    fn anchor_line_delta(&self, line: usize, computed: &[Option<usize>]) -> isize {
        let cst = self.cst;
        let count = cst.tokens.len();
        if let Some(first) = self.first_tok_on_line[line]
            && self.original.starts_line(first, count) == Some(false)
        {
            let mut base = first;
            while base > 0 && self.original.starts_line(base, count) == Some(false) {
                base -= 1;
            }
            let base_line = self.line_map.line_of(cst.tokens[base].token.range.start);
            if base_line < line && self.first_tok_on_line[base_line] == Some(base) {
                return self.line_delta(base_line, computed);
            }
        }
        self.line_delta(line, computed)
    }

    fn line_delta(&self, line: usize, computed: &[Option<usize>]) -> isize {
        if self.suppress_deltas.get() {
            return 0;
        }
        // A line the newline pass split off moves what is anchored to it by the delta of the
        // first token of its original line: `AddAnchorIndentationOperation` takes
        // `FirstTokenOfBaseTokenLine` in the original text (`{     Foo(\n"a");` keeps `"a"`
        // where it is when `{` stays, wherever `Foo` goes).
        let count = self.cst.tokens.len();
        if let Some(first) = self.first_tok_on_line[line]
            && self.original.starts_line(first, count) == Some(false)
        {
            let mut base = first;
            while base > 0 && self.original.starts_line(base, count) == Some(false) {
                base -= 1;
            }
            let base_line = self.line_map.line_of(self.cst.tokens[base].token.range.start);
            if base_line < line {
                return self.line_delta(base_line, computed);
            }
        }
        self.own_line_delta(line, computed)
    }

    /// How far `line` itself moves, for what moves with its tokens (a trailing comment, the
    /// rest of a block comment that starts on it), not with its anchor.
    fn own_line_delta(&self, line: usize, computed: &[Option<usize>]) -> isize {
        if self.suppress_deltas.get() {
            return 0;
        }
        self.line_target(line, computed) as isize - self.orig_cols[line] as isize
    }

    /// The line where the statement or member containing `tok_idx` starts, when `tok_idx`
    /// continues it (is not its first token).
    /// For the `{` or `}` (on their own lines) of a multi-line collection or array
    /// initializer that Roslyn leaves alone otherwise, the line of `new` they shift with:
    /// an array creation's braces always move with that line (they are aligned with it, and
    /// anchored); an object creation's only when that line is itself a continuation, moved
    /// by its statement's anchor (`ApplyBaseTokenIndentationChangesFromTo` of the
    /// initializer's alignment block relative to `new`).
    fn shifted_initializer_brace_line(&self, tok_idx: usize) -> Option<usize> {
        let cst = self.cst;
        if !self
            .options
            .new_line_before_open_brace
            .object_collection_array_initializers
        {
            return None;
        }
        let node = cst.tokens[tok_idx].parent;
        if !is_collection_initializer(cst, node) {
            return None;
        }
        let (open, _) = cst.brace_pair(node)?;
        let open_line = self.line_map.line_of(cst.tokens[open].token.range.start);
        if self.first_tok_on_line[open_line] != Some(open) {
            return None;
        }
        let parent = cst.nodes[node].parent?;
        let new_tok = cst.nodes[parent].first_tok;
        let new_line = self.line_map.line_of(cst.tokens[new_tok].token.range.start);
        if new_line >= open_line {
            return None;
        }
        // The `}` of an implicit array creation (`new[]`) is not in the alignment block
        // `IndentBlockFormattingRule` gives the contents of an `ArrayCreationExpression`
        // relative to its `{`: it only moves with the alignment block relative to the line
        // of `new`, when that line moved in the anchor phase.
        let implicit_array_close = cst.tokens[tok_idx].token.kind == SyntaxKind::CloseBrace
            && !explicit_array_creation(cst, parent);
        // An initializer item gets a line operation after `{` or `,`: it is placed before
        // anchors apply.
        let item_line = |first: usize| {
            first.checked_sub(1).is_some_and(|prev| {
                matches!(
                    cst.tokens[prev].token.kind,
                    SyntaxKind::OpenBrace | SyntaxKind::Comma
                ) && matches!(
                    cst.nodes[cst.tokens[prev].parent].kind,
                    SyntaxKind::InitializerExpression
                        | SyntaxKind::AnonymousObjectCreationExpression
                )
            })
        };
        // When the line of `new` is such an item, it did not move in the anchor phase: an
        // array initializer's `{` (no line operation) moves by its own anchor's delta, an
        // explicit array's `}` with it (the alignment block relative to `{`), and an implicit
        // array's `}` stays.
        // (The same when that line starts a switch expression arm, placed by a line operation
        // too, or with a closing delimiter, `}, new[]\n{`: what moved that line, if anything,
        // reaches an implicit array's `}` through `outer_block_shift`.)
        if cst.nodes[parent].kind == SyntaxKind::ArrayCreationExpression
            && self.first_tok_on_line[new_line].is_some_and(|first| {
                item_line(first)
                    || starts_switch_arm(cst, first)
                    || matches!(
                        cst.tokens[first].token.kind,
                        SyntaxKind::CloseBrace | SyntaxKind::CloseParen | SyntaxKind::CloseBracket
                    )
            })
        {
            return if implicit_array_close { None } else { self.anchor_line(open) };
        }
        match cst.nodes[parent].kind {
            // (It stays when the line of `new` starts a statement or member: that line is
            // placed by a line operation, before the anchors.)
            SyntaxKind::ArrayCreationExpression if implicit_array_close => self.first_tok_on_line
                [new_line]
                .filter(|&first| {
                    self.enclosing_construct_start_line(first).is_some()
                        && !follows_member_attributes(cst, first)
                })
                .map(|_| new_line),
            SyntaxKind::ArrayCreationExpression => Some(new_line),
            // (Nor when it starts a switch expression arm, which `TokenBasedFormattingRule`
            // gives a line operation too: it is placed in the first pass, no anchor moves it,
            // and `ApplyBaseTokenIndentationChangesFromTo` finds no change to pass on.)
            SyntaxKind::ObjectCreationExpression => self.first_tok_on_line[new_line]
                .filter(|&first| {
                    !item_line(first)
                        && !starts_switch_arm(cst, first)
                        && !follows_member_attributes(cst, first)
                })
                .and_then(|first| self.continued_construct_start_line(first))
                .map(|_| new_line),
            _ => None,
        }
    }

    /// For a statement starting on `stmt_line` in the body of a lambda: how far Roslyn moves
    /// that line (and the lambda body with it) only after the anchors. The statement is
    /// first indented from the original place of the lambda line, its continuation lines
    /// are anchored to it then, and the later move of the lambda body
    /// (`ApplyBaseTokenIndentationChangesFromTo`, `outer_lambda_shift`) does not reach them.
    /// A switch expression arm has a line operation like a statement; with `items`,
    /// `stmt_line` may also start an initializer item, which has one too.
    fn late_lambda_shift(
        &self,
        stmt_line: usize,
        path: &[usize],
        computed: &[Option<usize>],
        items: bool,
    ) -> Option<isize> {
        let cst = self.cst;
        let line_map = self.line_map;
        let stmt_pos = path.iter().rposition(|&id| {
            let k = cst.nodes[id].kind;
            (k.is_statement()
                || k == SyntaxKind::SwitchExpressionArm
                || (items && cst.parent_kind(id) == Some(SyntaxKind::InitializerExpression)))
                && first_token_line(cst, line_map, id) == stmt_line
        })?;
        let stmt = path[stmt_pos];
        let stmt_first = cst.nodes[stmt].first_tok;
        if self.first_tok_on_line[stmt_line] == Some(stmt_first) {
            // A statement starting its line has a line operation: every lambda body around
            // it may shift it.
            return self.outer_block_shift(&path[..stmt_pos], stmt_first, computed);
        }
        let block = cst.nodes[stmt].parent?;
        if cst.nodes[block].kind != SyntaxKind::Block {
            return None;
        }
        let lambda = cst.nodes[block].parent?;
        if cst.nodes[lambda].kind != SyntaxKind::LambdaExpression {
            return None;
        }
        let lambda_line = first_token_line(cst, line_map, lambda);
        let first = self.first_tok_on_line[lambda_line]?;
        // (Not a line placed before the anchors: a statement, an initializer item.)
        let item = first.checked_sub(1).is_some_and(|prev| {
            matches!(
                cst.tokens[prev].token.kind,
                SyntaxKind::OpenBrace | SyntaxKind::Comma
            ) && matches!(
                cst.nodes[cst.tokens[prev].parent].kind,
                SyntaxKind::InitializerExpression | SyntaxKind::AnonymousObjectCreationExpression
            )
        });
        if item || self.continued_construct_start_line(first).is_none() {
            return None;
        }
        let late = self.line_delta(lambda_line, computed);
        (late != 0).then_some(late)
    }

    /// How far Roslyn's last pass (`ApplyBaseTokenIndentationChangesFromTo` over the relative
    /// indent blocks) moves `line` after the anchors: the shift of an outer lambda body or
    /// initializer (`outer_block_shift`), unless the line was left to its anchor (moved lines
    /// are not moved again).
    fn late_line_shift(&self, line: usize, computed: &[Option<usize>]) -> isize {
        let Some(first) = self.first_tok_on_line[line] else {
            return 0;
        };
        // (`else`, `catch`, `finally` and the `while` of a `do` get line operations.)
        let clause = is_non_continuation_token(self.cst, first)
            && !matches!(
                self.cst.tokens[first].token.kind,
                SyntaxKind::CloseParen | SyntaxKind::CloseBracket
            );
        if self.anchored_line(line) && !clause {
            return 0;
        }
        let mut path = Vec::new();
        self.cst
            .fill_path_from_root(self.cst.tokens[first].parent, &mut path);
        self.outer_block_shift(&path, first, computed).unwrap_or(0)
    }

    /// The delta a continuation line with no line operation (`tok_idx` first on it) moves by
    /// with its anchor, the statement or member starting on `stmt_line`: that line's delta
    /// when the anchors apply. With `item_outer_anchor_line` (an initializer item starting on
    /// `stmt_line`, and the line of the anchor around it), the item is no anchor, also for a
    /// closing `)` or `]`.
    fn anchored_stmt_delta(
        &self,
        stmt_line: usize,
        delta_line: usize,
        item_outer_anchor_line: Option<(usize, usize)>,
        tok_idx: usize,
        path: &[usize],
        computed: &[Option<usize>],
    ) -> isize {
        let mut stmt_delta = self.anchor_line_delta(delta_line, computed);
        if let Some((item_line, outer)) = item_outer_anchor_line
            && item_line == stmt_line
        {
            // (A lambda inside the item is the innermost anchor of its body.)
            let anchor = self.anchor_line(tok_idx).filter(|&l| l >= item_line).unwrap_or(outer);
            // (By the delta its anchor's line has when the anchors apply: before an outer
            // lambda body or initializer shifts that line in the last pass.)
            stmt_delta = self
                .query_clause_first_pass_delta(anchor)
                .unwrap_or_else(|| self.anchor_phase_delta(anchor, computed));
        } else if let Some(late) = self.late_lambda_shift(stmt_line, path, computed, false) {
            // (A line the anchor leaves where it is is not recorded as moved, so the
            // later shift reaches it: it then moves like its statement.)
            if stmt_delta != late {
                stmt_delta -= late;
            }
        } else {
            // (A statement that does not start its line, `else if (`: its anchor is the first
            // token of that line, which the last pass may shift after the anchors too.)
            let late = self.late_line_shift(stmt_line, computed);
            if late != 0 && stmt_delta != late {
                stmt_delta -= late;
            }
        }
        stmt_delta
    }

    /// For a line starting with a query clause that has a line operation (not the first
    /// `from` nor `into`): the delta the clause's alignment block gives the line in the first
    /// pass, when `from`'s column then is known (`line_first_pass_delta`): `from` has no line
    /// operation (`var q =\n    (from x in xs\n    orderby\n        x.A`), or its line is
    /// itself a clause of an outer query. The lines anchored to the clause move by that delta
    /// in the anchor phase; when it is zero, they are not recorded as moved (`None`).
    fn query_clause_first_pass_delta(&self, clause_line: usize) -> Option<isize> {
        let clause_first = self.first_tok_on_line[clause_line]?;
        // (No anchor applies where spacing is suppressed.)
        if self.suppress_deltas.get() || !is_query_clause_line_op(self.cst, clause_first) {
            return None;
        }
        self.line_first_pass_delta(clause_line, 0)
            .filter(|&delta| delta != 0)
    }

    /// How far Roslyn's first pass (the line operations) moves `line`, when that is known
    /// without the anchors: not at all for a continuation line with no line operation, and
    /// for a query clause, to the column its query's `from` has then.
    fn line_first_pass_delta(&self, line: usize, depth: usize) -> Option<isize> {
        let cst = self.cst;
        let first = self.first_tok_on_line[line]?;
        if depth > 16 || self.original.starts_line(first, cst.tokens.len()) != Some(true) {
            return None;
        }
        if is_query_clause_line_op(cst, first) {
            let query = cst.nodes[cst.tokens[first].parent].parent?;
            let from_tok = cst.nodes[query].first_tok;
            let from_offset = cst.tokens[from_tok].token.range.start;
            let from_line = self.line_map.line_of(from_offset);
            if from_line >= line {
                return None;
            }
            let from_delta = self.line_first_pass_delta(from_line, depth + 1)?;
            let from_orig_col = visual_col_at(
                self.line_map.line_content(from_line),
                from_offset - self.line_map.starts[from_line],
                self.options.tab_width,
            );
            return Some(
                from_orig_col as isize + from_delta - self.orig_cols[line] as isize,
            );
        }
        if follows_nested_query_in(cst, first) {
            // (A nested query's `from` after `in` and a line break: one level past the outer
            // `from`, from that token's column then: `AddIndentBlockOperationsForFromClause`.)
            let outer_from = cst.nodes[cst.tokens[first - 1].parent].first_tok;
            let outer_offset = cst.tokens[outer_from].token.range.start;
            let outer_line = self.line_map.line_of(outer_offset);
            if outer_line >= line {
                return None;
            }
            let outer_delta = self.line_first_pass_delta(outer_line, depth + 1)?;
            let outer_col = visual_col_at(
                self.line_map.line_content(outer_line),
                outer_offset - self.line_map.starts[outer_line],
                self.options.tab_width,
            );
            return Some(
                (outer_col + self.unit_cols) as isize + outer_delta - self.orig_cols[line] as isize,
            );
        }
        let no_line_op = !starts_statement_or_member(cst, first)
            && (cst.tokens[first].token.kind == SyntaxKind::OpenParen
                || is_first_from_of_query(cst, first)
                || self.anchored_line(line));
        no_line_op.then_some(0)
    }

    /// The delta `line` has when the anchors apply (Roslyn's anchor phase), from its final
    /// delta: without the shift the last pass gives it (`late_line_shift`). A line anchored
    /// to it moves by that delta; when it is zero, the anchor leaves the line where it is and
    /// does not record it as moved, so the last pass shifts it like `line`: by `line`'s final
    /// delta then.
    fn anchor_phase_delta(&self, line: usize, computed: &[Option<usize>]) -> isize {
        let delta = self.line_delta(line, computed);
        match delta - self.late_line_shift(line, computed) {
            0 => delta,
            anchored => anchored,
        }
    }

    /// For the `{` of a switch expression that is a lambda's body, left where it was by the
    /// first pass (`ForceLinesIfOnSingleLine`) and moved by its anchor: the shift of an outer
    /// lambda body or initializer that moves the lines placed from it (its arms, `}`) after
    /// the anchors.
    fn anchored_switch_brace_shift(
        &self,
        path: &[usize],
        pos: usize,
        open_idx: usize,
        tok_idx: usize,
        computed: &[Option<usize>],
    ) -> Option<isize> {
        let cst = self.cst;
        let node_id = path[pos];
        if cst.nodes[node_id].kind != SyntaxKind::SwitchExpression
            || cst.parent_kind(node_id) != Some(SyntaxKind::LambdaExpression)
            || self.original.starts_line(open_idx, cst.tokens.len()) != Some(true)
            || self.for_trivia.get()
        {
            return None;
        }
        self.outer_block_shift(&path[..pos], tok_idx, computed)
    }

    /// Whether the first token of `line` is one Roslyn's first pass leaves where it was, for
    /// its anchor to move it (`AnchorOperationCandidate`): a token continuing its statement
    /// that already started a line (no line operation, or `ForceLinesIfOnSingleLine` between
    /// tokens already apart, like a lambda's `{`). Not an initializer item nor a token after
    /// a lambda body, which get line operations, nor a switch expression arm.
    fn anchored_line(&self, line: usize) -> bool {
        let cst = self.cst;
        let Some(first) = self.first_tok_on_line[line] else {
            return false;
        };
        let item = first.checked_sub(1).is_some_and(|prev| {
            matches!(
                cst.tokens[prev].token.kind,
                SyntaxKind::OpenBrace | SyntaxKind::Comma
            ) && matches!(
                cst.nodes[cst.tokens[prev].parent].kind,
                SyntaxKind::InitializerExpression
                    | SyntaxKind::AnonymousObjectCreationExpression
                    | SyntaxKind::SwitchExpression
            )
        });
        let lambda_open = cst.tokens[first].token.kind == SyntaxKind::OpenBrace
            && cst.nodes[cst.tokens[first].parent].kind == SyntaxKind::Block
            && cst.parent_kind(cst.tokens[first].parent) == Some(SyntaxKind::LambdaExpression);
        // (A switch label and a query clause's keyword get a line operation too.)
        let label = (cst.nodes[cst.tokens[first].parent].kind == SyntaxKind::SwitchLabel
            && cst.nodes[cst.tokens[first].parent].first_tok == first)
            || query_clause_line_operation(cst, first)
            || nested_query_start(cst, first);
        !item
            && !label
            && !follows_member_attributes(cst, first)
            && !follows_lambda_body(cst, first)
            && (lambda_open || self.continued_construct_start_line(first).is_some())
            && self.original.starts_line(first, cst.tokens.len()).unwrap_or(true)
    }

    /// The shift Roslyn's last pass (`ApplyBaseTokenIndentationChangesFromTo` over the
    /// relative indent blocks) gives the tokens of the body of the lambda or anonymous method
    /// whose body is `block`, when no outer block moved them first: its alignment blocks are
    /// relative to the first token on the line of the lambda's first token, then of `{`, and
    /// carry the shift of that token when its anchor moved it.
    fn lambda_body_shift(&self, block: usize, computed: &[Option<usize>]) -> isize {
        let cst = self.cst;
        let (Some((open, _)), Some(lambda)) = (cst.brace_pair(block), cst.nodes[block].parent)
        else {
            return 0;
        };
        let head_line = first_token_line(cst, self.line_map, lambda);
        let open_line = self.line_map.line_of(cst.tokens[open].token.range.start);
        [head_line, open_line]
            .into_iter()
            .map(|line| self.recorded_line_shift(line, computed))
            .find(|&delta| delta != 0)
            .unwrap_or(0)
    }

    /// The shift Roslyn's last pass gives a token, below the lambda bodies of `outer` (the
    /// nodes enclosing it, outermost first) that are past their `{`: the relative indent
    /// blocks are taken in the order they start, so the outermost lambda whose base moved
    /// shifts the whole body, nested lambdas included, before their own blocks are reached
    /// (a token is moved once). Lines their anchors moved before are not moved again.
    fn outer_lambda_shift(
        &self,
        outer: &[usize],
        tok_idx: usize,
        computed: &[Option<usize>],
    ) -> Option<isize> {
        let cst = self.cst;
        outer
            .iter()
            .filter_map(|&id| {
                let node = &cst.nodes[id];
                if node.kind == SyntaxKind::Block
                    && cst.parent_kind(id) == Some(SyntaxKind::LambdaExpression)
                {
                    return cst
                        .brace_pair(id)
                        .is_some_and(|(open, _)| open < tok_idx)
                        .then(|| self.lambda_body_shift(id, computed));
                }
                // An expression body is an indent block relative to the first token on the
                // line of the lambda's first token too.
                if node.kind == SyntaxKind::LambdaExpression
                    && let Some(body) = cst.direct_child_nodes_iter(id).last()
                    && cst.nodes[body].kind != SyntaxKind::Block
                    && cst.nodes[body].first_tok <= tok_idx
                {
                    let head_line = first_token_line(cst, self.line_map, id);
                    return Some(if self.anchored_line(head_line) {
                        self.line_delta(head_line, computed)
                    } else {
                        0
                    });
                }
                None
            })
            .find(|&d| d != 0)
    }

    /// Like `outer_lambda_shift`, for a token no line operation or anchor placed (the brace
    /// of a frozen initializer): the initializers of object, anonymous object, array and
    /// `with` creations are relative indent blocks too (`IndentBlockFormattingRule`'s
    /// alignment blocks, relative to the first token on the line of `new`, from `{` to `}`),
    /// so the outermost of these blocks or lambda bodies whose base line its anchor moved
    /// shifts the token.
    fn outer_block_shift(
        &self,
        outer: &[usize],
        tok_idx: usize,
        computed: &[Option<usize>],
    ) -> Option<isize> {
        let cst = self.cst;
        for (pos, &id) in outer.iter().enumerate() {
            let node = &cst.nodes[id];
            let braces = match node.kind {
                // A collection expression is an alignment block from `[` to `]` relative to the
                // first token on the line of the token before `[`
                // (`AddBracketIndentationOperation`). Of a multi-line one, only its `]` can
                // still move then: its pair is not spacing-suppressed (edge-exclusive lookup)
                // and has a line operation that is (after a trailing `,`), so it was not
                // anchored.
                SyntaxKind::CollectionExpression => {
                    if tok_idx + 1 != node.last_tok
                        || node.first_tok == 0
                        || cst.tokens[node.first_tok].token.kind != SyntaxKind::OpenBracket
                        || cst.tokens[tok_idx].token.kind != SyntaxKind::CloseBracket
                    {
                        continue;
                    }
                    let base = node.first_tok - 1;
                    let base_line = self.string_owner_line(
                        self.line_map.line_of(cst.tokens[base].token.range.start),
                    );
                    let delta = self.recorded_line_shift(base_line, computed);
                    if delta != 0 {
                        return Some(delta);
                    }
                    continue;
                }
                // The `{` of a switch expression that is a lambda's body is anchored
                // (`ForceLinesIfOnSingleLine`, when it already started a line), and its arms
                // and `}` are an alignment block relative to it
                // (`AddAlignmentBlockOperationRelativeToFirstTokenOnBaseTokenLine`): they move
                // by the `{`'s anchor delta in the last pass.
                SyntaxKind::SwitchExpression => {
                    let Some((open, close)) = cst.brace_pair(id) else { continue };
                    // Its braces are an alignment block relative to the first token on the
                    // line of its first token (`SetAlignmentBlockOperation`): when an anchor
                    // moved that line (`: x switch` continuing a `return`), the last pass
                    // shifts `{`, the arms and `}` (and the arms' continuation lines their
                    // anchor left where they were) by that delta.
                    if (open..=close).contains(&tok_idx) {
                        let base_line = first_token_line(cst, self.line_map, id);
                        if self.anchored_line(base_line) {
                            let delta = self.line_delta(base_line, computed);
                            if delta != 0 {
                                return Some(delta);
                            }
                        }
                    }
                    if tok_idx <= open
                        || tok_idx > close
                        || cst.parent_kind(id) != Some(SyntaxKind::LambdaExpression)
                        || self.original.starts_line(open, cst.tokens.len()) != Some(true)
                    {
                        continue;
                    }
                    let open_line = self.line_map.line_of(cst.tokens[open].token.range.start);
                    if self.first_tok_on_line[open_line] == Some(open) {
                        let delta = self.line_delta(open_line, computed);
                        if delta != 0 {
                            return Some(delta);
                        }
                    }
                    continue;
                }
                // A query is an alignment block relative to `from`, from its body (the
                // clause after the first `from`) to its end (`QueryExpressionFormattingRule`):
                // when an anchor moved the line of `from`, it shifts the lines after.
                SyntaxKind::QueryExpression => {
                    let Some(body) = cst.direct_child_nodes_iter(id).nth(1) else { continue };
                    if tok_idx < cst.nodes[body].first_tok || tok_idx > node.last_tok {
                        continue;
                    }
                    let base_line = first_token_line(cst, self.line_map, id);
                    if self.anchored_line(base_line) {
                        let delta = self.line_delta(base_line, computed);
                        if delta != 0 {
                            return Some(delta);
                        }
                    }
                    continue;
                }
                SyntaxKind::AnonymousObjectCreationExpression
                | SyntaxKind::ObjectCreationExpression
                | SyntaxKind::ArrayCreationExpression
                | SyntaxKind::WithExpression => cst.brace_pair(id).or_else(|| {
                    cst.direct_child_nodes_iter(id)
                        .find(|&c| cst.nodes[c].kind == SyntaxKind::InitializerExpression)
                        .and_then(|c| cst.brace_pair(c))
                }),
                _ => {
                    if let Some(shift) = self.outer_lambda_shift(&outer[pos..=pos], tok_idx, computed) {
                        return Some(shift);
                    }
                    continue;
                }
            };
            let Some((open, close)) = braces else { continue };
            if open > tok_idx || tok_idx > close {
                continue;
            }
            let delta = self.recorded_line_shift(first_token_line(cst, self.line_map, id), computed);
            if delta != 0 {
                return Some(delta);
            }
        }
        None
    }

    /// The change `previousChangesMap` holds for the first token of `line`, which
    /// `ApplyBaseTokenIndentationChangesFromTo` passes on to an indent block relative to that
    /// line: the delta of its anchor, or, for a closing delimiter (`}, items:\n[`,
    /// `), new List<int>\n{`), also the shift an earlier relative block gave it in the same
    /// pass. 0 when a line operation placed the token and nothing shifted it after.
    fn recorded_line_shift(&self, line: usize, computed: &[Option<usize>]) -> isize {
        let cst = self.cst;
        let Some(first) = self.first_tok_on_line[line] else { return 0 };
        let node = cst.tokens[first].parent;
        match cst.tokens[first].token.kind {
            // (The braces of a collection or array initializer get no line operation:
            // wrapping is suppressed there.)
            SyntaxKind::CloseBrace if !is_collection_initializer(cst, node) => {
                let mut path = Vec::new();
                cst.fill_path_from_root(node, &mut path);
                self.outer_block_shift(&path, first, computed).unwrap_or(0)
            }
            SyntaxKind::CloseBrace | SyntaxKind::CloseParen | SyntaxKind::CloseBracket => {
                self.line_delta(line, computed)
            }
            _ if self.anchored_line(line) => self.line_delta(line, computed),
            _ => 0,
        }
    }

    /// Where Roslyn puts the line of the `{` of a lambda body (`block`, at `path[pos]`) as a
    /// base for the body and `}`: its current place, unless an outer lambda shifts the body
    /// (`outer_lambda_shift`) while the line was left to its anchor: the body was then indented
    /// from the line's original place before anchors, and moves with the outer lambda.
    fn lambda_brace_line_cols(
        &self,
        path: &[usize],
        pos: usize,
        open_line: usize,
        tok_idx: usize,
        computed: &[Option<usize>],
    ) -> usize {
        // (A query clause has a line operation: the brace is aligned with the clause's column
        // in the first pass, and both take the same later shifts.)
        if !self.for_trivia.get()
            && self.anchored_line(open_line)
            && !self.first_tok_on_line[open_line]
                .is_some_and(|first| is_query_clause_line_op(self.cst, first))
            && let Some(shift) = self.outer_block_shift(&path[..pos], tok_idx, computed)
        {
            return (self.orig_cols[open_line] as isize + shift).max(0) as usize;
        }
        // The lambda's own first block is relative to the line of its first token: when that
        // line starts with a `}`, `)` or `]` the last pass shifted (`}, e =>\n{`), the body,
        // placed from the original line of `{`, takes that shift and not the anchor delta
        // `{` moved by.
        if !self.for_trivia.get()
            && let Some(&lambda) = pos.checked_sub(1).and_then(|p| path.get(p))
            && self.cst.nodes[path[pos]].kind == SyntaxKind::Block
            && self.cst.nodes[lambda].kind == SyntaxKind::LambdaExpression
            && tok_idx > self.cst.nodes[path[pos]].first_tok
            && self.anchored_line(open_line)
            && let head_line = first_token_line(self.cst, self.line_map, lambda)
            && head_line < open_line
            && self.first_tok_on_line[head_line].is_some_and(|t| {
                matches!(
                    self.cst.tokens[t].token.kind,
                    SyntaxKind::CloseBrace | SyntaxKind::CloseParen | SyntaxKind::CloseBracket
                )
            })
            && let shift = self.recorded_line_shift(head_line, computed)
            && shift != 0
        {
            return (self.orig_cols[open_line] as isize + shift).max(0) as usize;
        }
        // In a declaration whose spacing `ignore` suppresses, no base token delta reaches the
        // brace: it stays where the first pass put it, from the line's place before the last
        // pass shifted it, when that line starts with the declaration's first token (whose pair
        // is not suppressed, so the line itself got the shift).
        if !self.for_trivia.get()
            && self.suppress_deltas.get()
            && self.first_tok_on_line[open_line].is_some_and(|t| !self.declaration_pairs[t])
        {
            self.suppress_deltas.set(false);
            let late = self.late_line_shift(open_line, computed);
            self.suppress_deltas.set(true);
            return (self.line_target(open_line, computed) as isize - late).max(0) as usize;
        }
        self.line_target(open_line, computed)
    }

    fn continued_construct_start_line(&self, tok_idx: usize) -> Option<usize> {
        if matches!(
            self.cst.tokens[tok_idx].token.kind,
            SyntaxKind::CloseBrace | SyntaxKind::CloseParen | SyntaxKind::CloseBracket
        ) {
            return None;
        }
        self.enclosing_construct_start_line(tok_idx)
    }

    /// The line of the anchor token of the smallest anchor operation
    /// (`AnchorIndentationFormattingRule`) around `tok_idx`, which is not its first token:
    /// the first token of the enclosing lambda, switch expression arm, statement, accessor
    /// or member. (An anchor's span starts after its anchor token, so the first token of a
    /// lambda belongs to the anchor around the lambda.)
    fn anchor_line(&self, tok_idx: usize) -> Option<usize> {
        let mut node = Some(self.cst.tokens[tok_idx].parent);
        while let Some(id) = node {
            let n = &self.cst.nodes[id];
            // A block in a switch section is anchored to the section's first token, up to
            // its `}`: that anchor covers the section's labels.
            if n.kind == SyntaxKind::SwitchSection
                && tok_idx > n.first_tok
                && self.cst.direct_child_nodes_iter(id).any(|child| {
                    self.cst.nodes[child].kind == SyntaxKind::Block
                        && tok_idx < self.cst.nodes[child].last_tok
                })
            {
                let start = self.cst.tokens[n.first_tok].token.range.start;
                return Some(self.line_map.line_of(start));
            }
            if matches!(
                n.kind,
                SyntaxKind::LambdaExpression
                    | SyntaxKind::SwitchExpressionArm
                    | SyntaxKind::AccessorDeclaration
            ) || n.kind.is_statement()
                || n.kind.is_member_declaration()
            {
                if n.first_tok == tok_idx {
                    if n.kind == SyntaxKind::LambdaExpression {
                        node = n.parent;
                        continue;
                    }
                    return None;
                }
                let start = self.cst.tokens[n.first_tok].token.range.start;
                return Some(self.line_map.line_of(start));
            }
            node = n.parent;
        }
        None
    }

    /// For the `;` of an empty statement after a `}` that ends a statement, already on a
    /// line of its own: `TokenBasedFormattingRule` gives it `ForceLinesIfOnSingleLine`, so it
    /// is left to its anchor, the anchor of the block holding it
    /// (`AnchorIndentationFormattingRule`: a nested block's `{`, else the first token of the
    /// block's owner). The line of that anchor's base token.
    fn empty_statement_anchor_line(&self, tok_idx: usize) -> Option<usize> {
        let cst = self.cst;
        let statement = cst.tokens[tok_idx].parent;
        if cst.tokens[tok_idx].token.kind != SyntaxKind::Semicolon
            || cst.nodes[statement].kind != SyntaxKind::EmptyStatement
            || tok_idx == 0
            || cst.tokens[tok_idx - 1].token.kind != SyntaxKind::CloseBrace
            || self.original.starts_line(tok_idx, cst.tokens.len()) != Some(true)
        {
            return None;
        }
        // (The `}` must end a statement: not an initializer or a lambda in an expression.)
        let mut node = Some(cst.tokens[tok_idx - 1].parent);
        let mut ends_statement = false;
        while let Some(id) = node {
            if cst.nodes[id].last_tok != tok_idx {
                break;
            }
            if cst.nodes[id].kind.is_statement() {
                ends_statement = true;
                break;
            }
            node = cst.nodes[id].parent;
        }
        if !ends_statement {
            return None;
        }
        let block = cst.nodes[statement].parent?;
        if cst.nodes[block].kind != SyntaxKind::Block {
            return None;
        }
        let anchor = match cst.nodes[block].parent {
            Some(owner) if cst.nodes[owner].kind != SyntaxKind::Block => cst.nodes[owner].first_tok,
            _ => cst.nodes[block].first_tok,
        };
        Some(self.line_map.line_of(cst.tokens[anchor].token.range.start))
    }

    /// The line where the statement or member containing `tok_idx` starts, unless `tok_idx`
    /// is its first token.
    fn enclosing_construct_start_line(&self, tok_idx: usize) -> Option<usize> {
        let mut node = Some(self.cst.tokens[tok_idx].parent);
        while let Some(id) = node {
            let n = &self.cst.nodes[id];
            if n.kind.is_statement() || n.kind.is_member_declaration() {
                if n.first_tok == tok_idx {
                    return None;
                }
                let start = self.cst.tokens[n.first_tok].token.range.start;
                return Some(self.line_map.line_of(start));
            }
            node = n.parent;
        }
        None
    }

    fn indent_cols_for_leading_trivia(
        &self,
        owner_tok: Option<usize>,
        computed: &[Option<usize>],
        path_buf: &mut Vec<usize>,
        cont_lines_buf: &mut Vec<usize>,
    ) -> usize {
        let Some(tok_idx) = owner_tok else {
            return 0;
        };
        // `csharp_indent_labels = flush_left` is an absolute zero indent block over the label
        // whose span reaches the next token (`CreateIndentBlockOperation` without a span):
        // comments after the label's `:` are at column 0 too.
        if self.options.indent_labels == LabelIndentation::FlushLeft
            && let Some(prev) = tok_idx.checked_sub(1)
            && self.cst.tokens[prev].token.kind == SyntaxKind::Colon
            && self.cst.nodes[self.cst.tokens[prev].parent].kind == SyntaxKind::LabeledStatement
        {
            return 0;
        }
        let tok = self.cst.tokens[tok_idx].token;
        self.for_trivia.set(true);
        let owner_cols = self.indent_cols_of_token(tok_idx, computed, path_buf, cont_lines_buf);
        self.for_trivia.set(false);

        // Comments immediately preceding `}` sit inside the block that `}` closes.
        if tok.kind == SyntaxKind::CloseBrace {
            let parent_id = self.cst.tokens[tok_idx].parent;
            let parent_kind = self.cst.nodes[parent_id].kind;
            let base = if self.braces_indented(parent_id) {
                owner_cols.saturating_sub(self.unit_cols)
            } else {
                owner_cols
            };
            if parent_kind == SyntaxKind::SwitchStatement {
                let labels = if self.options.indent_switch_labels {
                    base + self.unit_cols
                } else {
                    base
                };
                // Roslyn indents them like the contents of the last section (unless that
                // section starts with a block kept at label level).
                let last_section = self
                    .cst
                    .direct_child_nodes_iter(parent_id)
                    .filter(|&id| self.cst.nodes[id].kind == SyntaxKind::SwitchSection)
                    .last();
                let Some(section) = last_section else {
                    return labels;
                };
                let starts_with_block = self
                    .cst
                    .direct_child_nodes_iter(section)
                    .find(|&id| self.cst.nodes[id].kind != SyntaxKind::SwitchLabel)
                    .is_some_and(|id| self.cst.nodes[id].kind == SyntaxKind::Block);
                let contents_indented = if starts_with_block {
                    self.options.indent_case_contents_when_block
                } else {
                    self.options.indent_case_contents
                };
                return if contents_indented {
                    labels + self.unit_cols
                } else {
                    labels
                };
            }
            // (`csharp_indent_block_contents` only applies to blocks, see below.)
            return if parent_kind != SyntaxKind::Block || self.options.indent_block_contents {
                base + self.unit_cols
            } else {
                base
            };
        }

        // `csharp_indent_braces` indents a `{` by an indent block over the brace's own span
        // (`IndentUserSettingsFormattingRule`): the comments before it stay a level left.
        if tok.kind == SyntaxKind::OpenBrace
            && self.braces_indented(self.cst.tokens[tok_idx].parent)
            && !self.anonymous_method_braces_indented(self.cst.tokens[tok_idx].parent)
        {
            return owner_cols.saturating_sub(self.unit_cols);
        }

        // Comments immediately preceding `)` or `]` get its indentation when Roslyn reformats
        // their trivia (`PreserveLinesWithGivenIndentation`: no new-line operation between
        // the tokens); the caller keeps those Roslyn leaves alone (at their base indentation).
        if matches!(tok.kind, SyntaxKind::CloseParen | SyntaxKind::CloseBracket) {
            return owner_cols;
        }

        owner_cols
    }

    /// Indentation of a line starting inside (or at a brace of) a property pattern, matching
    /// Roslyn: a `{` on its own line aligns with the line that starts its pattern (the
    /// enclosing statement, switch arm or subpattern), one level deeper inside the
    /// parentheses of a control-flow header; contents are one level deeper than `{` and
    /// `}` aligns with `{`.
    fn property_pattern_indent(
        &self,
        tok_idx: usize,
        tok_line: usize,
        path: &[usize],
        computed: &[Option<usize>],
    ) -> Option<usize> {
        let cst = self.cst;
        let line_map = self.line_map;
        let (open_idx, close_idx) = self.pattern_braces.innermost(tok_idx)?;
        let open_line = line_map.line_of(cst.tokens[open_idx].token.range.start);
        let open_starts_line = self.first_tok_on_line[open_line] == Some(open_idx);

        if tok_idx == open_idx {
            // A `{` that starts a switch expression arm is the arm's first token: it gets
            // the arm's indentation, like any other arm.
            let holder = cst.tokens[open_idx].parent;
            if cst.nodes[holder].kind == SyntaxKind::SwitchExpressionArm
                && cst.nodes[holder].first_tok == open_idx
            {
                return None;
            }
            // `csharp_indent_braces` adds a level to a property pattern's braces.
            let braces = if self.options.indent_braces { self.unit_cols } else { 0 };
            return Some(self.pattern_open_brace_cols(open_idx, path, computed) + braces);
        }
        if open_line >= tok_line {
            return None;
        }
        // A nested pattern opened at the end of a line (`Method: {`): its contents are one
        // level past that line, and `}` aligns with it.
        //
        // With a missing `}`, the block indentation of the contents (`{`'s next token to the
        // token before `}`) and the alignment block relative to `{`'s line (`{`'s next token
        // to `}`) cover the same span: both end where the next real token starts. Roslyn's
        // `FormattingContext.AddIndentBlockOperation` ignores the second operation for a span
        // it already has, so the contents align with the first token of `{`'s line,
        // wherever `{` is.
        let unclosed = self.pattern_braces.is_unclosed(open_idx);
        // A line continuing a subpattern (`Left: A\n    or B`) keeps its column relative to
        // the line where the subpattern starts, wherever the pattern's `{` is.
        if tok_idx != close_idx {
            let element_start = self.pattern_element_start(open_idx, tok_idx);
            if element_start < tok_idx {
                let start_line = line_map.line_of(cst.tokens[element_start].token.range.start);
                // (Not when the newline pass just created the start line: it has no
                // indentation.)
                if start_line > open_line
                    && start_line < tok_line
                    && self.orig_cols[start_line] > 0
                {
                    // Roslyn shifts it with its anchor (the switch arm, the statement, or the
                    // `switch` statement of a case label), not with the subpattern's own line.
                    let delta = self.anchor_line(tok_idx).map_or(0, |l| self.line_delta(l, computed));
                    return Some((self.orig_cols[tok_line] as isize + delta).max(0) as usize);
                }
            }
        }
        if !open_starts_line
            && !unclosed
            && self.pattern_braces.enclosing(open_idx).is_none()
            && (self.in_list_pattern(open_idx) || self.in_pattern_parens(open_idx))
            && let Some(cols) = self.original.base_indentation_at(
                tok_idx,
                cst.tokens.len(),
                &FormattedColumns {
                    cst,
                    line_map,
                    line_target_cols: computed,
                    first_tok_on_line: self.first_tok_on_line,
                    tab_width: self.options.tab_width,
                },
            )
        {
            // In a list pattern, the contents of a property pattern whose `{` follows its
            // type (`_, C {`) are relative to the first token on the line of `{` (its
            // `AddAlignmentBlockOperationRelativeToFirstTokenOnBaseTokenLine`), and its `}` to
            // the line of the list's `[` (the alignment block of the braces): ask the emulated
            // interval tree, like for the `{`. (`csharp_indent_braces` adds a level to `}`.)
            let braces = if tok_idx == close_idx && self.options.indent_braces {
                self.unit_cols
            } else {
                0
            };
            return Some(cols + braces);
        }
        if !open_starts_line && !unclosed {
            // The `}` of a top-level pattern whose `{` ends a line: the braces are an
            // alignment block relative to the first token on the line where the pattern's
            // parent starts (`case`, the switch arm, the `is` expression).
            if tok_idx == close_idx && self.pattern_braces.enclosing(open_idx).is_none() {
                let holder = cst.tokens[open_idx].parent;
                let base_line = self.string_owner_line(first_token_line(cst, line_map, holder));
                if base_line < tok_line {
                    let braces = if self.options.indent_braces { self.unit_cols } else { 0 };
                    return Some(self.line_target(base_line, computed) + braces);
                }
            }
            self.pattern_braces.enclosing(open_idx)?;
            let line_cols = self.line_target(open_line, computed);
            return Some(if tok_idx == close_idx {
                line_cols + if self.options.indent_braces { self.unit_cols } else { 0 }
            } else {
                line_cols + self.unit_cols
            });
        }
        let brace_cols = self.line_target(open_line, computed);
        if tok_idx == close_idx {
            // The braces are an alignment block relative to the pattern's first token line:
            // with `csharp_indent_braces`, `}` is one level past the indented `{`.
            return Some(brace_cols + if self.options.indent_braces { self.unit_cols } else { 0 });
        }
        let unit = if unclosed { 0 } else { self.unit_cols };
        Some(brace_cols + unit)
    }

    /// The unmatched `[` that encloses token `idx`, if it is the innermost open group.
    fn enclosing_open_bracket(&self, idx: usize) -> Option<usize> {
        let mut depth = 0i32;
        for i in (0..idx).rev() {
            match self.cst.tokens[i].token.kind {
                SyntaxKind::CloseBrace | SyntaxKind::CloseParen | SyntaxKind::CloseBracket => {
                    depth += 1;
                }
                SyntaxKind::OpenBrace | SyntaxKind::OpenParen => {
                    if depth == 0 {
                        return None;
                    }
                    depth -= 1;
                }
                SyntaxKind::OpenBracket => {
                    if depth == 0 {
                        return Some(i);
                    }
                    depth -= 1;
                }
                _ => {}
            }
        }
        None
    }

    fn starts_line(&self, idx: usize) -> bool {
        let line = self.line_map.line_of(self.cst.tokens[idx].token.range.start);
        self.first_tok_on_line[line] == Some(idx)
    }

    /// Whether the token at `idx` is inside the brackets of a list pattern.
    /// Whether the innermost group open before `idx` is the `(` of a positional or
    /// parenthesized pattern (a `(` of the pattern holder itself, after `is` or `case`).
    fn in_pattern_parens(&self, idx: usize) -> bool {
        let cst = self.cst;
        let holder = cst.tokens[idx].parent;
        if !matches!(
            cst.nodes[holder].kind,
            SyntaxKind::BinaryExpression | SyntaxKind::SwitchLabel | SyntaxKind::SwitchExpressionArm
        ) {
            return false;
        }
        let start = cst.nodes[holder].first_tok;
        let mut depth = 0i32;
        let mut i = idx;
        while i > start {
            i -= 1;
            match cst.tokens[i].token.kind {
                SyntaxKind::CloseBrace | SyntaxKind::CloseParen | SyntaxKind::CloseBracket => {
                    depth += 1;
                }
                SyntaxKind::OpenBrace | SyntaxKind::OpenBracket => {
                    if depth == 0 {
                        return false;
                    }
                    depth -= 1;
                }
                SyntaxKind::OpenParen => {
                    if depth == 0 {
                        // (An arm holds its pattern from its first token; `is` and `case`
                        // come before the pattern of the others.)
                        return cst.tokens[i].parent == holder
                            && (cst.nodes[holder].kind == SyntaxKind::SwitchExpressionArm
                                || (start..i).any(|t| {
                                    let token = cst.tokens[t].token;
                                    cst.tokens[t].parent == holder
                                        && (token.is_keyword("is") || token.is_keyword("case"))
                                }));
                    }
                    depth -= 1;
                }
                _ => {}
            }
        }
        false
    }

    fn in_list_pattern(&self, idx: usize) -> bool {
        let tokens = &self.cst.tokens;
        let mut depth = 0i32;
        let mut i = idx;
        while i > 0 {
            i -= 1;
            let tok = tokens[i].token;
            match tok.kind {
                SyntaxKind::CloseBrace | SyntaxKind::CloseParen | SyntaxKind::CloseBracket => {
                    depth += 1;
                }
                SyntaxKind::OpenBrace | SyntaxKind::OpenParen => {
                    if depth == 0 {
                        return false;
                    }
                    depth -= 1;
                }
                SyntaxKind::OpenBracket => {
                    if depth == 0 {
                        let prev = i.checked_sub(1).map(|p| tokens[p].token);
                        return prev.is_some_and(|p| {
                            matches!(
                                p.kind,
                                SyntaxKind::Colon
                                    | SyntaxKind::Comma
                                    | SyntaxKind::OpenParen
                                    | SyntaxKind::OpenBracket
                            ) || ["is", "and", "or", "not", "case"].iter().any(|k| p.is_keyword(k))
                        });
                    }
                    depth -= 1;
                }
                SyntaxKind::Semicolon => return false,
                _ => {}
            }
        }
        false
    }

    /// First token of the subpattern of the property pattern opened at `open_idx` that
    /// contains `tok_idx` (the token after the enclosing `{` or the previous `,`).
    fn pattern_element_start(&self, open_idx: usize, tok_idx: usize) -> usize {
        // Scan forward so that commas inside nested `[...]`/`(...)`/`{...}` groups that
        // contain `tok_idx` do not count as separators of this pattern.
        let mut start = open_idx + 1;
        let mut depth = 0i32;
        for (i, entry) in self.cst.tokens[..tok_idx].iter().enumerate().skip(open_idx + 1) {
            match entry.token.kind {
                SyntaxKind::OpenBrace | SyntaxKind::OpenParen | SyntaxKind::OpenBracket => {
                    depth += 1;
                }
                SyntaxKind::CloseBrace | SyntaxKind::CloseParen | SyntaxKind::CloseBracket => {
                    depth -= 1;
                }
                SyntaxKind::Comma if depth == 0 => start = i + 1,
                _ => {}
            }
        }
        start
    }

    /// For the `{` of a property pattern in an element of a list pattern, the base token of
    /// its alignment block (`IndentBlockFormattingRule`: the first token of the recursive
    /// pattern's parent): the list's `[` when the recursive pattern is the element itself
    /// (`[_, Foo\n{`), else the element's first token (`[not Foo\n{`, `[.. Foo\n{`,
    /// `[A or B\n{`). `None` elsewhere, or when the element is not that simple.
    fn list_pattern_brace_base(&self, open_idx: usize) -> Option<usize> {
        let tokens = &self.cst.tokens;
        // The first token of the recursive pattern: skip its positional clause and type.
        let mut start = open_idx;
        loop {
            let p = start.checked_sub(1)?;
            let tok = tokens[p].token;
            let skip_to = |open: SyntaxKind, close: SyntaxKind| -> Option<usize> {
                let mut depth = 0i32;
                let mut i = p;
                loop {
                    let k = tokens[i].token.kind;
                    if k == close {
                        depth += 1;
                    } else if k == open {
                        depth -= 1;
                        if depth == 0 {
                            return Some(i);
                        }
                    }
                    i = i.checked_sub(1)?;
                }
            };
            match tok.kind {
                SyntaxKind::CloseParen if start == open_idx => {
                    start = skip_to(SyntaxKind::OpenParen, SyntaxKind::CloseParen)?;
                }
                SyntaxKind::Operator if tok.text == ">" => {
                    // A generic type's argument list.
                    let mut depth = 0i32;
                    let mut i = p;
                    loop {
                        match tokens[i].token.text.as_str() {
                            ">" => depth += 1,
                            "<" => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            ";" | "{" | "}" => return None,
                            _ => {}
                        }
                        i = i.checked_sub(1)?;
                    }
                    start = i;
                }
                SyntaxKind::Operator if matches!(tok.text.as_str(), "?" | "::") => start = p,
                SyntaxKind::Dot => start = p,
                SyntaxKind::Identifier => start = p,
                SyntaxKind::Keyword | SyntaxKind::ContextualKeyword
                    if !matches!(tok.text.as_str(), "not" | "and" | "or" | "is" | "case" | "when") =>
                {
                    start = p;
                }
                _ => break,
            }
        }
        let before = tokens[start.checked_sub(1)?].token;
        let direct = matches!(before.kind, SyntaxKind::OpenBracket | SyntaxKind::Comma);
        if !direct && !matches!(before.text.as_str(), "not" | "and" | "or" | "..") {
            return None;
        }
        // The delimiter before the element: the list's `[` or a `,` directly inside it.
        let mut depth = 0i32;
        let mut i = start;
        let delimiter = loop {
            i = i.checked_sub(1)?;
            match tokens[i].token.kind {
                SyntaxKind::CloseBrace | SyntaxKind::CloseParen | SyntaxKind::CloseBracket => {
                    depth += 1;
                }
                SyntaxKind::OpenBrace | SyntaxKind::OpenParen => {
                    if depth == 0 {
                        return None;
                    }
                    depth -= 1;
                }
                SyntaxKind::OpenBracket => {
                    if depth == 0 {
                        break i;
                    }
                    depth -= 1;
                }
                SyntaxKind::Comma if depth == 0 => break i,
                SyntaxKind::Semicolon => return None,
                _ => {}
            }
        };
        // (`in_list_pattern` tells a list pattern's `[` from other brackets.)
        if !self.in_list_pattern(delimiter + 1) {
            return None;
        }
        if !direct {
            return Some(delimiter + 1);
        }
        let mut depth = 0i32;
        let mut i = delimiter + 1;
        loop {
            i = i.checked_sub(1)?;
            match tokens[i].token.kind {
                SyntaxKind::CloseBrace | SyntaxKind::CloseParen | SyntaxKind::CloseBracket => {
                    depth += 1;
                }
                SyntaxKind::OpenBracket if depth == 0 => return Some(i),
                SyntaxKind::OpenBrace | SyntaxKind::OpenParen | SyntaxKind::OpenBracket => {
                    depth -= 1;
                }
                _ => {}
            }
        }
    }

    fn pattern_open_brace_cols(
        &self,
        open_idx: usize,
        path: &[usize],
        computed: &[Option<usize>],
    ) -> usize {
        let cst = self.cst;
        let line_map = self.line_map;
        let unit = self.unit_cols;
        // The `{` has a line operation (`TokenBasedFormattingRule`), so its column is
        // `GetBaseIndentation` at its position: the indentation of the interval Roslyn's
        // interval tree search finds there, the brace's own alignment block or another one
        // (`&& xs is\n[\n    {` keeps the `{` where it is). Ask the emulated tree first; the
        // rules below approximate it when the tree is not available (syntax errors).
        if let Some(cols) = self.original.base_indentation_at(
            open_idx,
            cst.tokens.len(),
            &FormattedColumns {
                cst,
                line_map,
                line_target_cols: computed,
                first_tok_on_line: self.first_tok_on_line,
                tab_width: self.options.tab_width,
            },
        ) {
            return cols;
        }
        // In an element of a list pattern, the brace aligns with the first token on the line
        // of its alignment block's base token (`RelativeToFirstTokenOnBaseTokenLine`), one
        // level deeper when that token starts an `if` or `while` statement whose condition
        // holds the base (`IndentIfConditionOfAnchorToken`).
        if let Some(base) = self.list_pattern_brace_base(open_idx) {
            let base_line = line_map.line_of(cst.tokens[base].token.range.start);
            let open_line = line_map.line_of(cst.tokens[open_idx].token.range.start);
            if base_line < open_line {
                let first = self.first_tok_on_line[base_line];
                let in_condition = path.iter().any(|&id| {
                    matches!(
                        cst.nodes[id].kind,
                        SyntaxKind::IfStatement | SyntaxKind::WhileStatement
                    ) && Some(cst.nodes[id].first_tok) == first
                        && cst
                            .delim_pair(id, SyntaxKind::OpenParen, SyntaxKind::CloseParen)
                            .is_some_and(|(open_p, close_p)| open_p < base && base < close_p)
                });
                let extra = if in_condition { unit } else { 0 };
                return self.line_target(base_line, computed) + extra;
            }
        }
        // Inside a list pattern, a `{` whose base token `list_pattern_brace_base` does not
        // find (a parenthesized element) keeps its column relative to its anchor line.
        let own_line = line_map.line_of(cst.tokens[open_idx].token.range.start);
        let orig_open = self.orig_cols[own_line];
        let in_list_pattern = self.in_list_pattern(open_idx);
        let rel = |anchor: usize, aligned: usize| -> usize {
            if orig_open > 0 && in_list_pattern {
                (orig_open as isize + self.line_delta(anchor, computed)).max(0) as usize
            } else {
                aligned
            }
        };

        // Nested property pattern (`Method:\n{`): align with the line where the subpattern
        // starts, i.e. the first token after the enclosing `{` or the previous `,`.
        if let Some((outer_open, _)) = self.pattern_braces.enclosing(open_idx) {
            let mut start = open_idx;
            let mut depth = 0i32;
            let mut i = open_idx;
            while i > outer_open + 1 {
                i -= 1;
                match cst.tokens[i].token.kind {
                    SyntaxKind::CloseBrace | SyntaxKind::CloseParen | SyntaxKind::CloseBracket => {
                        depth += 1;
                    }
                    SyntaxKind::OpenBrace | SyntaxKind::OpenParen | SyntaxKind::OpenBracket => {
                        depth -= 1;
                    }
                    SyntaxKind::Comma if depth == 0 => break,
                    _ => {}
                }
                start = i;
            }
            let start_line = line_map.line_of(cst.tokens[start].token.range.start);
            let open_line = line_map.line_of(cst.tokens[open_idx].token.range.start);
            if start_line < open_line && self.first_tok_on_line[start_line] == Some(start) {
                // Kept relative only under a list `[` that starts its own line
                // (`Sources:\n[\n    {`), aligned when the `[` ends the subpattern's line.
                let aligned = self.line_target(start_line, computed);
                return match self.enclosing_open_bracket(open_idx) {
                    Some(bracket) if self.starts_line(bracket) => rel(start_line, aligned),
                    _ => aligned,
                };
            }
            let outer_line = line_map.line_of(cst.tokens[outer_open].token.range.start);
            return rel(outer_line, self.line_target(outer_line, computed) + unit);
        }

        // Inside the parentheses of a control-flow header: one level past the statement.
        for &node_id in path.iter().rev() {
            let kind = cst.nodes[node_id].kind;
            if kind == SyntaxKind::SwitchLabel && !label_when_precedes(cst, node_id, open_idx) {
                let label_line = first_token_line(cst, line_map, node_id);
                return self.line_target(label_line, computed);
            }
            if is_control_flow_body_parent(kind) || kind == SyntaxKind::SwitchStatement {
                if let Some((open_p, close_p)) =
                    cst.delim_pair(node_id, SyntaxKind::OpenParen, SyntaxKind::CloseParen)
                    && open_p < open_idx
                    && open_idx < close_p
                {
                    let header = declaration_header_line(cst, line_map, node_id);
                    // In a pattern combined with `or`/`and`, the property pattern's alignment
                    // block is relative to the first token of the combined pattern
                    // (`IndentBlockFormattingRule.AddAlignmentBlockOperation`): the brace
                    // aligns with that token's line, one level deeper when that is the
                    // header's line (`IndentIfConditionOfAnchorToken`). There is none when
                    // that token is the brace itself.
                    if let Some(&is_expr) = path
                        .iter()
                        .rev()
                        .take_while(|&&id| id != node_id)
                        .find(|&&id| is_is_pattern_expression(cst, id))
                        && has_top_level_pattern_combinator(cst, is_expr)
                        && let Some(pattern_start) = cst
                            .direct_child_tokens_iter(is_expr)
                            .find(|&t| cst.tokens[t].token.is_keyword("is"))
                            .map(|t| t + 1)
                        && pattern_start < open_idx
                    {
                        let base_line =
                            line_map.line_of(cst.tokens[pattern_start].token.range.start);
                        let extra = if base_line == header { unit } else { 0 };
                        return rel(base_line, self.line_target(base_line, computed) + extra);
                    }
                    // A pattern combined with `or`/`and` that starts its own line aligns
                    // with the statement itself.
                    let combined = path
                        .iter()
                        .rev()
                        .take_while(|&&id| id != node_id)
                        .find(|&&id| is_is_pattern_expression(cst, id))
                        .is_some_and(|&is_expr| {
                            let open_line =
                                line_map.line_of(cst.tokens[open_idx].token.range.start);
                            first_token_line(cst, line_map, is_expr) < open_line
                                && has_top_level_pattern_combinator(cst, is_expr)
                        });
                    if !combined
                        && let Some(&is_expr) = path
                            .iter()
                            .rev()
                            .take_while(|&&id| id != node_id)
                            .find(|&&id| is_is_pattern_expression(cst, id))
                    {
                        // An `is` on a continuation line of the header (`&& x is T\n{`):
                        // the brace aligns with that line.
                        let is_line = first_token_line(cst, line_map, is_expr);
                        let open_line = line_map.line_of(cst.tokens[open_idx].token.range.start);
                        if is_line > header && is_line < open_line {
                            return rel(is_line, self.line_target(is_line, computed));
                        }
                    }
                    let extra = if combined { 0 } else { unit };
                    return rel(header, self.line_target(header, computed) + extra);
                }
                break;
            }
            if is_continuation_anchor(kind) {
                let header = declaration_header_line(cst, line_map, node_id);
                // An `is` pattern that starts on a continuation line (`=> x is\n{`,
                // `&& y is T\n{`): the brace aligns with that line.
                if let Some(&is_expr) = path
                    .iter()
                    .rev()
                    .take_while(|&&id| id != node_id)
                    .find(|&&id| is_is_pattern_expression(cst, id))
                {
                    let is_line = first_token_line(cst, line_map, is_expr);
                    let open_line = line_map.line_of(cst.tokens[open_idx].token.range.start);
                    // (A pattern combined with `or`/`and` aligns with the statement instead.)
                    let combined = has_top_level_pattern_combinator(cst, is_expr);
                    if is_line > header && is_line < open_line && !combined {
                        return rel(is_line, self.line_target(is_line, computed));
                    }
                }
                return rel(header, self.line_target(header, computed));
            }
        }
        let open_line = line_map.line_of(cst.tokens[open_idx].token.range.start);
        self.orig_cols[open_line]
    }

    /// Computes the CST-driven indentation column (in visual columns) for the token at `tok_idx`
    /// assuming it is the first non-trivia token on its line.
    fn indent_cols_of_token(
        &self,
        tok_idx: usize,
        computed: &[Option<usize>],
        path: &mut Vec<usize>,
        cont_lines: &mut Vec<usize>,
    ) -> usize {
        let cst = self.cst;
        let line_map = self.line_map;
        let options = self.options;
        let unit = self.unit_cols;

        let tok = cst.tokens[tok_idx].token;
        let tok_line = line_map.line_of(tok.range.start);
        let orig_tok_cols = self.orig_cols[tok_line];
        cst.fill_path_from_root(cst.tokens[tok_idx].parent, path);

        // A continuation line of a `case` label (`case X\n    when cond:`) has no line
        // operation, and a switch section is no anchor (`AnchorIndentationFormattingRule`):
        // it moves with the anchor of the `switch` statement, not with the label.
        if let Some(&label) = path
            .iter()
            .rev()
            .find(|&&n| cst.nodes[n].kind == SyntaxKind::SwitchLabel)
            && tok_idx != cst.nodes[label].first_tok
            && tok_line > first_token_line(cst, line_map, label)
            // (Except a property pattern opened on its own line: it aligns with `case`.)
            && !self.pattern_braces.innermost(tok_idx).is_some_and(|(open, _)| {
                let open_line = line_map.line_of(cst.tokens[open].token.range.start);
                self.first_tok_on_line[open_line] == Some(open)
                    && !label_when_precedes(cst, label, open)
            })
            // (Nor a pattern's `}` or the first token of one of its subpatterns: they get a
            // line operation, `* }`, `{ *` or `, *`.)
            && !self.pattern_braces.innermost(tok_idx).is_some_and(|(open, close)| {
                open != tok_idx
                    && (tok_idx == close || self.pattern_element_start(open, tok_idx) == tok_idx)
            })
        {
            let delta = self.anchor_line(tok_idx).map_or(0, |l| self.anchor_phase_delta(l, computed));
            return (orig_tok_cols as isize + delta).max(0) as usize;
        }

        if self.suppress_deltas.get() && self.unjoined_in_declaration(tok_idx) {
            return orig_tok_cols;
        }

        if (self.kr_anchored_brace(tok_idx)
            || self.kr_anchored_clause_keyword(tok_idx)
            || self.kr_anchored_pattern_brace(tok_idx))
            && let Some(cols) = self.anchored_cols(tok_idx, computed)
        {
            // The whole line moves by the anchor's delta, also a `/* */` comment before the
            // token on it: the line starts that much before the token's new column.
            let before = self
                .original
                .column(tok_idx, cst.tokens.len())
                .map_or(0, |own| own.saturating_sub(orig_tok_cols));
            return cols.saturating_sub(before);
        }

        if let Some(cols) = self.property_pattern_indent(tok_idx, tok_line, path, computed) {
            return cols;
        }

        let mut cols: usize = 0;
        // Track lines that already contributed a `+unit` continuation indent so nested constructs
        // opened on the same line (e.g., `Foo(Bar(\n    x))`) never double-indent.
        cont_lines.clear();
        // Track the active statement/member anchor line for expression continuation checks.
        let mut active_stmt_anchor_line: Option<usize> = None;
        // For a declaration anchor whose attributes start on an earlier line: its header line
        // and the line of its first `[`, whose delta the continuation lines take.
        let mut anchor_delta_line: Option<(usize, usize)> = None;
        // With an initializer item as `active_stmt_anchor_line`, the anchor Roslyn uses for
        // the item's continuation lines.
        let mut item_outer_anchor_line: Option<(usize, usize)> = None;

        for (pos, &node_id) in path.iter().enumerate() {
            let node = &cst.nodes[node_id];
            let kind = node.kind;
            let next_child_on_path = path.get(pos + 1).copied();

            // -----------------------------------------------------------------
            // 1. Brace-delimited containers
            // -----------------------------------------------------------------
            // A switch expression that ends with a `,` before its missing `}` puts its arms at
            // the level of the line of its `{` (verified with `dotnet format`). Roslyn's arm
            // loop only leaves the `}` missing after a zero-width arm, so a `,` always comes
            // before it: a real one, or a missing one when the arms end at a `)` or `]`
            // (`F(x switch { 1 => 2);`). (csfmt also ends the arms at a `;`, which Roslyn takes
            // for a `,` before going on; its arms are indented.)
            if kind == SyntaxKind::SwitchExpression
                && let Some(open_idx) = cst.unclosed_brace(node_id)
                && tok_idx > open_idx
                && (cst.tokens[node.last_tok - 1].token.kind == SyntaxKind::Comma
                    || cst.tokens.get(node.last_tok).is_some_and(|t| {
                        matches!(t.token.kind, SyntaxKind::CloseParen | SyntaxKind::CloseBracket)
                    }))
            {
                let open_line = line_map.line_of(cst.tokens[open_idx].token.range.start);
                return self.line_target(open_line, computed);
            }
            // A switch expression arm holding several property patterns (`{ } or { }`) has
            // no single brace pair in the flat CST, but Roslyn's `IndentUserSettingsFormattingRule`
            // indents the `{` of each property pattern clause by its own indent block: the
            // arm's first `{` gets that level like the `{` of an arm with one pattern.
            let arm_pattern_pair = || {
                (kind == SyntaxKind::SwitchExpressionArm
                    && node.first_tok == tok_idx
                    && tok.kind == SyntaxKind::OpenBrace)
                    .then(|| self.pattern_braces.innermost(tok_idx))
                    .flatten()
                    .filter(|&(open, _)| open == tok_idx)
            };
            if let Some((open_idx, close_idx)) =
                brace_pair_or_unclosed(cst, node_id).or_else(arm_pattern_pair)
            {
                let open_line = line_map.line_of(cst.tokens[open_idx].token.range.start);
                // (A `{` left to its anchor does not place its block's contents or `}`.)
                // (Nor does one kept on its own line in a declaration under `ignore`, when the
                // contents and `}` are relative to the line of `new`: they go where that
                // line's alignment block puts them.)
                let open_starts_line = self.first_tok_on_line[open_line] == Some(open_idx)
                    && !self.kr_anchored_brace(open_idx)
                    && !(self.declaration_pairs[open_idx]
                        && (kind == SyntaxKind::AnonymousObjectCreationExpression
                            || self.initializer_alignment_base(node_id).is_some())
                        && self.unjoined_in_declaration(open_idx));
                let lambda_body = kind == SyntaxKind::Block
                    && cst.parent_kind(node_id) == Some(SyntaxKind::LambdaExpression);

                if tok_idx == open_idx {
                    // A lambda's `{` that Roslyn moves to its own line gets a line operation:
                    // it is indented from the line of the lambda's first token (its alignment
                    // block) before anchors, then shifted with an outer lambda body
                    // (`outer_lambda_shift`), not with that line's anchor.
                    // So it goes where that line ends up, unless the line was left to its
                    // anchor and an outer lambda shifts the body.
                    if lambda_body
                        && open_starts_line
                        && self.original.starts_line(open_idx, cst.tokens.len()) == Some(false)
                        && let Some(lambda) = node.parent
                        && let head_line =
                            self.string_owner_line(first_token_line(cst, line_map, lambda))
                        && head_line < open_line
                    {
                        let mut cols = if self.anchored_line(head_line)
                            && let Some(shift) =
                                self.outer_lambda_shift(&path[..pos], tok_idx, computed)
                        {
                            (self.orig_cols[head_line] as isize + shift).max(0) as usize
                        } else {
                            self.line_target(head_line, computed)
                        };
                        if self.braces_indented(node_id) {
                            cols += unit;
                        }
                        return cols;
                    }
                    // Roslyn aligns a switch expression's `{` with the first token of the
                    // line where the switch expression (its governing expression) starts,
                    // and the `{` of an object initializer or anonymous type with the line
                    // where the owning expression starts.
                    let anchor_node = match kind {
                        SyntaxKind::SwitchExpression => Some(node_id),
                        SyntaxKind::InitializerExpression
                            if !is_collection_initializer(cst, node_id) =>
                        {
                            cst.nodes[node_id].parent
                        }
                        _ => None,
                    };
                    if let Some(anchor_node) = anchor_node
                        && open_starts_line
                    {
                        let mut start_line = first_token_line(cst, line_map, anchor_node);
                        // A line that begins inside a multi-line string belongs to the line
                        // where that string starts.
                        while let Some(first) = self.first_tok_on_line[start_line]
                            && first > 0
                            && cst.tokens[first - 1].token.range.end > line_map.starts[start_line]
                        {
                            let owner = line_map.line_of(cst.tokens[first - 1].token.range.start);
                            if owner >= start_line {
                                break;
                            }
                            start_line = owner;
                        }
                        // The body of a lambda is not an indentation block for Roslyn: a
                        // switch expression there keeps its braces where they were.
                        // (Its `{` gets `ForceLinesIfOnSingleLine`, as the `{` of a lambda
                        // body: it is anchored, by the delta of its anchor's line when the
                        // anchors apply, before an outer lambda body shifts that line.)
                        // (One the newline pass moved to its own line gets its line in the
                        // first pass, like any brace.)
                        if kind == SyntaxKind::SwitchExpression
                            && start_line < open_line
                            && cst.parent_kind(node_id) == Some(SyntaxKind::LambdaExpression)
                            && self.original.starts_line(open_idx, cst.tokens.len()) != Some(false)
                        {
                            let delta = self.anchor_phase_delta(start_line, computed);
                            return (orig_tok_cols as isize + delta).max(0) as usize;
                        }
                        if start_line < open_line {
                            // (Placed in the first pass from that line's original place when
                            // an outer lambda body shifts it later, like a lambda's brace.)
                            let mut cols = if matches!(
                                kind,
                                SyntaxKind::InitializerExpression | SyntaxKind::SwitchExpression
                            ) {
                                self.lambda_brace_line_cols(path, pos, start_line, tok_idx, computed)
                            } else {
                                self.line_target(start_line, computed)
                            };
                            if self.braces_indented(node_id) {
                                cols += unit;
                            }
                            return cols;
                        }
                    }
                    if let Some(stmt_line) = active_stmt_anchor_line {
                        let owner_start_line = brace_owner_start_line(cst, line_map, path, pos);
                        let orig_stmt = self.orig_cols[stmt_line];
                        let mut stmt_delta = self.line_delta(stmt_line, computed);
                        // A lambda's `{` already on its own line is anchored to the lambda's
                        // first token: it moves as its statement did before an outer lambda
                        // body shifted it.
                        if lambda_body
                            && open_starts_line
                            && self.original.starts_line(open_idx, cst.tokens.len()) != Some(false)
                            && let Some(late) =
                                self.late_lambda_shift(stmt_line, path, computed, true)
                            && stmt_delta != late
                        {
                            stmt_delta -= late;
                        }
                        if owner_start_line > stmt_line {
                            // Roslyn keeps a continuation brace where it was relative to
                            // its statement, even at column 0. (A lambda body's brace is
                            // anchored to the line where the lambda starts, which may move
                            // otherwise than its statement; its anchor token is its first
                            // token, attributes included.)
                            let lambda_line = cst.nodes[node_id]
                                .parent
                                .filter(|_| kind == SyntaxKind::Block)
                                .filter(|&p| cst.nodes[p].kind == SyntaxKind::LambdaExpression)
                                .map(|p| first_token_line(cst, line_map, p))
                                .filter(|&l| l > stmt_line && l < open_line);
                            // (By that line's delta in the anchor phase: the last pass
                            // may shift the line after, but not the brace, already moved.)
                            let delta = match lambda_line {
                                Some(l) => self.anchor_phase_delta(l, computed),
                                None => stmt_delta,
                            };
                            cols = (orig_tok_cols as isize + delta).max(0) as usize;
                        } else if open_line > stmt_line
                            && ((kind == SyntaxKind::InitializerExpression
                                && orig_tok_cols > orig_stmt)
                                || (kind == SyntaxKind::Block
                                    && cst.parent_kind(node_id)
                                        == Some(SyntaxKind::LambdaExpression)))
                        {
                            // Manually aligned initializer brace (e.g. `new Expr[]\n    {`).
                            // The `{` of a lambda or anonymous method body on its own line
                            // has no indentation rule in Roslyn: it is only anchored to
                            // its statement, so it keeps its column relative to it even
                            // when it is left of the statement.
                            cols = (orig_tok_cols as isize + stmt_delta).max(0) as usize;
                        }
                    }
                    // The `{` of an anonymous method on its own line gets no line operation
                    // (`ForceLinesIfOnSingleLine`): its `csharp_indent_braces` block does not
                    // move it (one moved there by the newline pass already has it).
                    if self.braces_indented(node_id) && !self.anonymous_method_braces_indented(node_id) {
                        cols += unit;
                    }
                    return cols;
                }

                if tok_idx == close_idx {
                    // When `{` started its own line earlier, align `}` directly with `{`.
                    if open_line < tok_line && open_starts_line {
                        let switch_braces = if self.braces_indented(node_id)
                            && cst.nodes[node_id].kind == SyntaxKind::SwitchExpression
                        {
                            unit
                        } else {
                            0
                        };
                        if lambda_body {
                            return self
                                .lambda_brace_line_cols(path, pos, open_line, tok_idx, computed)
                                + if self.anonymous_method_braces_indented(node_id) { unit } else { 0 };
                        }
                        if let Some(shift) =
                            self.anchored_switch_brace_shift(path, pos, open_idx, tok_idx, computed)
                        {
                            return (self.orig_cols[open_line] as isize + shift).max(0) as usize
                                + switch_braces;
                        }
                        // (An anonymous method's `{` keeps its place: its `}` gets the
                        // `csharp_indent_braces` level relative to it. A switch expression's
                        // `}` is aligned with its `{`, the base of its alignment block.)
                        let open_cols = if kind == SyntaxKind::SwitchExpression {
                            self.line_target(open_line, computed)
                        } else {
                            self.nesting_target(open_line, computed)
                        };
                        return open_cols
                            + switch_braces
                            + if self.anonymous_method_braces_indented(node_id) { unit } else { 0 };
                    }
                    // A `}` gets a line operation (`TokenBasedFormattingRule`), and the braces
                    // of a lambda body, an anonymous object or the initializer of an object
                    // creation or `with` expression are an alignment block relative to the
                    // first token on the line of their base token (`{` itself for a lambda
                    // body, else `new` or the first token of the expression): a `}` closing a
                    // `{` that ends a line aligns with that line.
                    let alignment_base = if open_line >= tok_line {
                        None
                    } else if kind == SyntaxKind::Block
                        && cst.parent_kind(node_id) == Some(SyntaxKind::LambdaExpression)
                    {
                        Some(open_idx)
                    } else if kind == SyntaxKind::SwitchExpression {
                        // (Its `{`-based alignment block, from `AddBlockIndentationOperation`,
                        // overrides the one based on the governing expression.)
                        Some(open_idx)
                    } else if kind == SyntaxKind::AnonymousObjectCreationExpression {
                        Some(node.first_tok)
                    } else if kind == SyntaxKind::InitializerExpression
                        && !is_collection_initializer(cst, node_id)
                    {
                        node.parent
                            .filter(|&p| {
                                matches!(
                                    cst.nodes[p].kind,
                                    SyntaxKind::ObjectCreationExpression
                                        | SyntaxKind::AnonymousObjectCreationExpression
                                        | SyntaxKind::WithExpression
                                )
                            })
                            .map(|p| cst.nodes[p].first_tok)
                    } else {
                        None
                    };
                    if let Some(base) = alignment_base {
                        let base_line =
                            self.string_owner_line(line_map.line_of(cst.tokens[base].token.range.start));
                        let mut cols = if lambda_body
                            || matches!(
                                kind,
                                SyntaxKind::AnonymousObjectCreationExpression
                                    | SyntaxKind::InitializerExpression
                                    | SyntaxKind::SwitchExpression
                            )
                        {
                            self.lambda_brace_line_cols(path, pos, base_line, tok_idx, computed)
                        } else {
                            self.line_target(base_line, computed)
                        };
                        if self.braces_indented(node_id) {
                            cols += unit;
                        }
                        return cols;
                    }
                    if let Some(stmt_line) = active_stmt_anchor_line {
                        let owner_start_line = brace_owner_start_line(cst, line_map, path, pos);
                        if owner_start_line > stmt_line {
                            let stmt_delta = self.line_delta(stmt_line, computed);
                            // Roslyn keeps a continuation brace where it was relative to
                            // its statement, even at column 0.
                            cols = (orig_tok_cols as isize + stmt_delta).max(0) as usize;
                        }
                    }
                    if self.braces_indented(node_id) {
                        cols += unit;
                    }
                    return cols;
                }

                if tok_idx > open_idx && tok_idx < close_idx {
                    // A lambda body whose `}` is missing: the alignment block around its
                    // braces and its indent block then span the same text (both end at the
                    // missing tokens after it), and the alignment block, with no indentation
                    // delta, places the contents (`IndentBlockFormattingRule`).
                    let unit = if lambda_body && cst.brace_pair(node_id).is_none() { 0 } else { unit };
                    // A `,` that starts a line between the members of an object initializer,
                    // an anonymous type or an enum: no rule gives the pair before it a line
                    // operation, so Roslyn leaves it where it is, moved only with its
                    // alignment block's base token (the creation expression's line) or, in an
                    // enum, with its anchor (`AnchorIndentationFormattingRule`: the enum
                    // declaration's, as the members' anchors end before the `,`). As an anchor
                    // candidate, it moves by the delta that line has in the anchor phase,
                    // before the last pass shifts it. (A query clause, `select new T`, has its
                    // first-pass delta then: its `from`, in an outer clause, is only shifted in
                    // the last pass.)
                    if tok.kind == SyntaxKind::Comma
                        && cst.tokens[tok_idx].parent == node_id
                        && self.original.starts_line(tok_idx, cst.tokens.len()) == Some(true)
                        && let Some(base) = if matches!(
                            kind,
                            SyntaxKind::AnonymousObjectCreationExpression
                                | SyntaxKind::EnumDeclaration
                        ) {
                            Some(node.first_tok)
                        } else {
                            self.initializer_alignment_base(node_id)
                        }
                    {
                        let base_line = line_map.line_of(cst.tokens[base].token.range.start);
                        let delta = self
                            .query_clause_first_pass_delta(base_line)
                            .unwrap_or_else(|| self.anchor_phase_delta(base_line, computed));
                        return (orig_tok_cols as isize + delta).max(0) as usize;
                    }
                    // K&R lambda body (`}, y => {`, `.Then(() => {`) or braces on a line that
                    // starts by closing an earlier argument (`}, n => new {`): one level past
                    // the line holding `{`, like Roslyn.
                    // Only braces with one of Roslyn's alignment blocks
                    // (`IndentBlockFormattingRule.AddAlignmentBlockOperation`) are relative to
                    // a line: the base token's (the object creation or `with` expression's
                    // first token for its initializer). A plain block (a method or `foreach`
                    // body after `) {`) or a `switch` section list is indented from its
                    // enclosing block, whatever line holds its `{`.
                    let aligned_to_open_line = || match kind {
                        SyntaxKind::Block | SyntaxKind::SwitchStatement => false,
                        SyntaxKind::InitializerExpression => node
                            .parent
                            .filter(|&p| {
                                matches!(
                                    cst.nodes[p].kind,
                                    SyntaxKind::ObjectCreationExpression
                                        | SyntaxKind::WithExpression
                                )
                            })
                            .is_none_or(|p| {
                                first_token_line(cst, line_map, p) == open_line
                            }),
                        _ => true,
                    };
                    let open_line_closes = || {
                        self.first_tok_on_line[open_line].is_some_and(|t| {
                            matches!(
                                cst.tokens[t].token.kind,
                                SyntaxKind::CloseBrace
                                    | SyntaxKind::CloseParen
                                    | SyntaxKind::CloseBracket
                            )
                        }) && aligned_to_open_line()
                    };
                    // The contents of an initializer whose `{` ends a line: one level past
                    // the first token on the line of the expression's first token (its
                    // alignment block), wherever the enclosing constructs put that line.
                    if open_line < tok_line
                        && !open_starts_line
                        && let Some(base) = self.initializer_alignment_base(node_id)
                        && let base_line = self.string_owner_line(
                            line_map.line_of(cst.tokens[base].token.range.start),
                        )
                        && base_line < tok_line
                    {
                        // (Like its `}`: from the place of that line before the anchors when
                        // an outer block shifts the contents after them.)
                        cols = self.lambda_brace_line_cols(path, pos, base_line, tok_idx, computed) + unit;
                        active_stmt_anchor_line = None;
                        cont_lines.clear();
                        continue;
                    }
                    if open_line < tok_line
                        && !open_starts_line
                        && ((kind == SyntaxKind::Block
                            && cst.parent_kind(node_id) == Some(SyntaxKind::LambdaExpression))
                            || kind == SyntaxKind::SwitchExpression
                            || open_line_closes())
                        && active_stmt_anchor_line.is_some_and(|l| l < open_line)
                    {
                        // (The alignment block of a lambda body or a switch expression is
                        // relative to the first token on the line of `{`: Roslyn's
                        // `FirstTokenOfBaseTokenLine` goes on past a multi-line string that
                        // ends on that line.)
                        let base_line = self.string_owner_line(open_line);
                        // (Like a lambda body's, from the place of that line before the
                        // anchors when an outer block shifts it after them.)
                        cols = if lambda_body || kind == SyntaxKind::SwitchExpression {
                            self.lambda_brace_line_cols(path, pos, base_line, tok_idx, computed)
                        } else {
                            self.line_target(open_line, computed)
                        };
                        if kind != SyntaxKind::Block || options.indent_block_contents {
                            cols += unit;
                        }
                        active_stmt_anchor_line = None;
                        cont_lines.clear();
                        continue;
                    }
                    if open_line < tok_line && open_starts_line {
                        let brace_col = if lambda_body {
                            self.lambda_brace_line_cols(path, pos, open_line, tok_idx, computed)
                        } else if let Some(shift) =
                            self.anchored_switch_brace_shift(path, pos, open_idx, tok_idx, computed)
                        {
                            (self.orig_cols[open_line] as isize + shift).max(0) as usize
                        } else if kind == SyntaxKind::SwitchExpression {
                            self.line_target(open_line, computed)
                        } else {
                            self.nesting_target(open_line, computed)
                        };
                        cols = if self.braces_indented(node_id)
                            && !braces_align_with_open_brace_line(cst, node_id)
                        {
                            brace_col.saturating_sub(unit)
                        } else {
                            brace_col
                        };
                    } else if let Some(stmt_line) = active_stmt_anchor_line {
                        let owner_start_line = brace_owner_start_line(cst, line_map, path, pos);
                        if owner_start_line > stmt_line && !cont_lines.contains(&stmt_line) {
                            let owner_col = self.line_target(owner_start_line, computed);
                            if owner_col > cols {
                                cols = owner_col;
                            } else {
                                cols += unit;
                            }
                            cont_lines.push(stmt_line);
                        }
                    }

                    // SwitchStatement indentation is governed by SwitchSection below.
                    // `csharp_indent_block_contents = false` only drops the indent block of
                    // a `Block` (`IndentBlockFormattingRule.AddBlockIndentationOperation`):
                    // type, namespace, accessor and initializer bodies stay indented.
                    if kind != SyntaxKind::SwitchStatement
                        && (kind != SyntaxKind::Block || options.indent_block_contents)
                    {
                        cols += unit;
                    }

                    // Entering a block resets expression-continuation tracking for statements inside it.
                    active_stmt_anchor_line = None;
                    cont_lines.clear();
                    continue;
                }
            }

            // -----------------------------------------------------------------
            // 2. SwitchSection (`case` / `default` labels and case contents)
            // -----------------------------------------------------------------
            if kind == SyntaxKind::SwitchSection {
                if options.indent_switch_labels {
                    cols += unit;
                }
                if let Some(child_id) = next_child_on_path {
                    let child_kind = cst.nodes[child_id].kind;
                    if child_kind != SyntaxKind::SwitchLabel {
                        // Roslyn decides by the section's first statement: when it is a
                        // block, every statement of the section (a trailing `break;` too)
                        // follows `indent_case_contents_when_block`.
                        let first_statement_is_block = cst
                            .direct_child_nodes_iter(node_id)
                            .find(|&id| cst.nodes[id].kind != SyntaxKind::SwitchLabel)
                            .is_some_and(|id| cst.nodes[id].kind == SyntaxKind::Block);
                        if first_statement_is_block {
                            if options.indent_case_contents_when_block {
                                cols += unit;
                            }
                        } else if options.indent_case_contents {
                            cols += unit;
                        }
                    }
                }
                active_stmt_anchor_line = None;
                cont_lines.clear();
                continue;
            }

            // -----------------------------------------------------------------
            // 3. LabeledStatement (`label:`) & Clause resets (`else`/`catch`/`finally`)
            // -----------------------------------------------------------------
            if kind == SyntaxKind::LabeledStatement {
                if tok_idx == node.first_tok {
                    return match options.indent_labels {
                        LabelIndentation::FlushLeft => 0,
                        // Roslyn's unindent block runs from the label's identifier to its
                        // `:` (AddUnindentBlockOperation): comments before the label sit at
                        // the enclosing block's statement level, column 0 in top-level code.
                        LabelIndentation::OneLessThanCurrent if self.for_trivia.get() => cols,
                        LabelIndentation::OneLessThanCurrent => cols.saturating_sub(unit),
                        LabelIndentation::NoChange => cols,
                    };
                }
                active_stmt_anchor_line = None;
                cont_lines.clear();
                continue;
            }
            if matches!(
                kind,
                SyntaxKind::ElseClause | SyntaxKind::CatchClause | SyntaxKind::FinallyClause
            ) {
                active_stmt_anchor_line = Some(declaration_header_line(cst, line_map, node_id));
                cont_lines.clear();
            }

            // -----------------------------------------------------------------
            // 4. Braceless control-flow statements (`if (c)\n    stmt;`)
            // -----------------------------------------------------------------
            if is_control_flow_body_parent(kind)
                && let Some(child_id) = next_child_on_path
            {
                let child_kind = cst.nodes[child_id].kind;
                if child_kind.is_statement() && child_kind != SyntaxKind::Block {
                    // `else if` on one line is a chain; an `if` on the line after `else` is an
                    // embedded statement like any other (AddEmbeddedStatementsIndentationOperation).
                    if (kind == SyntaxKind::ElseClause
                        && child_kind == SyntaxKind::IfStatement
                        && first_token_line(cst, line_map, child_id)
                            == first_token_line(cst, line_map, node_id))
                        || (kind == SyntaxKind::UsingStatement
                            && child_kind == SyntaxKind::UsingStatement)
                        || (kind == SyntaxKind::FixedStatement
                            && child_kind == SyntaxKind::FixedStatement)
                        || (options.preprocessor_symbols.is_none()
                            && starts_with_else_or_elif_directive(cst, child_id))
                    {
                        active_stmt_anchor_line = None;
                        cont_lines.clear();
                        continue;
                    }
                    // An embedded statement that owns an embedded statement itself (`lock (x)
                    // if (...)`) gets no indentation when it was written on the line of the
                    // token before it: Roslyn decides on the document before formatting, so a
                    // line break added later (`csharp_preserve_single_line_statements =
                    // false`) leaves it at the outer statement's column.
                    let child_first = cst.nodes[child_id].first_tok;
                    if is_embedded_statement_owner(child_kind)
                        && child_first > 0
                        && self.original.starts_line(child_first, cst.tokens.len()) == Some(false)
                    {
                        active_stmt_anchor_line = None;
                        cont_lines.clear();
                        continue;
                    }
                    // An embedded statement written on the header's line is not indented when it
                    // owns an embedded statement itself (`IsEmbeddedStatementOwner`: `else
                    // while (x)\n    F();`); others are, but only the lines of a statement
                    // with its own braces take that level (`else switch (x)\n    {`, `else
                    // try`, `if (a) checked`): what other statements spread over lines is
                    // aligned to the first token of the header's line (lambda bodies,
                    // initializers, switch expressions) or anchored to it.
                    let braced = matches!(
                        child_kind,
                        SyntaxKind::SwitchStatement
                            | SyntaxKind::TryStatement
                            | SyntaxKind::CheckedStatement
                            | SyntaxKind::UnsafeStatement
                    );
                    if braced
                        || first_token_line(cst, line_map, child_id)
                            != first_token_line(cst, line_map, node_id)
                    {
                        cols += unit;
                    }
                    active_stmt_anchor_line = None;
                    cont_lines.clear();
                    continue;
                }
                // Control-flow condition continuation: `if (a &&\n    b)` or `do { ... } while (\n    cond)`
                if !child_kind.is_statement()
                    && !matches!(
                        child_kind,
                        SyntaxKind::ElseClause
                            | SyntaxKind::CatchClause
                            | SyntaxKind::FinallyClause
                    )
                    && let Some((open_p, close_p)) =
                        cst.delim_pair(node_id, SyntaxKind::OpenParen, SyntaxKind::CloseParen)
                    && tok_idx > open_p
                    && tok_idx < close_p
                {
                    let open_line = line_map.line_of(cst.tokens[open_p].token.range.start);
                    let child_start_line = first_token_line(cst, line_map, child_id);
                    // A brace construct nested in the condition places its own lines (line
                    // operations of a block's statements, the alignment blocks of a switch
                    // expression or an initializer, the `}` of a block): only the `{` of a
                    // lambda body, which has none, is left to the statement's anchor. So does
                    // a query (`foreach (var x in\n    from y in ys\n    select y)`): its
                    // clauses get line operations and its alignment block, only its first
                    // token is a continuation.
                    let in_inner_braces = || {
                        path[pos + 1..].iter().any(|&id| {
                            if cst.nodes[id].kind == SyntaxKind::QueryExpression {
                                return tok_idx > cst.nodes[id].first_tok;
                            }
                            let Some((open, close)) = cst.brace_pair(id) else {
                                return false;
                            };
                            if cst.nodes[id].kind == SyntaxKind::Block {
                                open < tok_idx && tok_idx <= close
                            } else {
                                matches!(
                                    cst.nodes[id].kind,
                                    SyntaxKind::SwitchExpression
                                        | SyntaxKind::InitializerExpression
                                        | SyntaxKind::AnonymousObjectCreationExpression
                                ) && open <= tok_idx
                                    && tok_idx <= close
                            }
                        })
                    };
                    if child_start_line > open_line {
                        if orig_tok_cols > self.orig_cols[open_line] && !in_inner_braces() {
                            // (No line operation: it moves with the statement's anchor, by the
                            // delta of the statement's line then, not of the line of `(`:
                            // `} while (` moves otherwise than `do` with
                            // `csharp_indent_braces`.)
                            let stmt_line = declaration_header_line(cst, line_map, node_id);
                            let delta =
                                self.anchored_stmt_delta(stmt_line, stmt_line, None, tok_idx, path, computed);
                            return (orig_tok_cols as isize + delta).max(0) as usize;
                        }
                        if !cont_lines.contains(&open_line) {
                            cols += unit;
                            cont_lines.push(open_line);
                        }
                        // Prevent Step 8 from double-indenting `do { ... } while (\n cond)`.
                        let stmt_line = declaration_header_line(cst, line_map, node_id);
                        if !cont_lines.contains(&stmt_line) {
                            cont_lines.push(stmt_line);
                        }
                    }
                }
            }

            // -----------------------------------------------------------------
            // 5. CollectionExpression (`[ ... ]`) — C# 12 collection literals
            // -----------------------------------------------------------------
            if kind == SyntaxKind::CollectionExpression
                && let Some((open_b, close_b)) =
                    cst.delim_pair(node_id, SyntaxKind::OpenBracket, SyntaxKind::CloseBracket)
            {
                let open_b_line = line_map.line_of(cst.tokens[open_b].token.range.start);
                let open_b_starts_line = self.first_tok_on_line[open_b_line] == Some(open_b);

                if tok_idx == open_b && open_b_starts_line && starts_expression_statement(cst, node_id) {
                    // Roslyn aligns the `[` of a collection expression with the first token on
                    // the line of the token before it (as the `{` of an initializer), which a
                    // statement that starts with one also gets: after a block's `{`, the
                    // statement is at the column of the `{`.
                    let prev_line = line_map.line_of(cst.tokens[tok_idx - 1].token.range.start);
                    return self.line_target(prev_line, computed);
                }
                if tok_idx == open_b {
                    if let Some(stmt_line) = active_stmt_anchor_line
                        && tok_line > stmt_line
                    {
                        let orig_stmt = self.orig_cols[stmt_line];
                        let target_stmt = self.line_target(stmt_line, computed);
                        let delta_line = match anchor_delta_line {
                            Some((header, first)) if header == stmt_line => first,
                            _ => stmt_line,
                        };
                        let stmt_delta = self.anchored_stmt_delta(
                            stmt_line,
                            delta_line,
                            item_outer_anchor_line,
                            tok_idx,
                            path,
                            computed,
                        );
                        if orig_tok_cols > orig_stmt
                            || (orig_tok_cols >= orig_stmt && orig_stmt == target_stmt)
                        {
                            return (orig_tok_cols as isize + stmt_delta).max(0) as usize;
                        }
                    }
                } else if tok_idx == close_b {
                    if open_b_line < tok_line && open_b_starts_line {
                        return self.line_target(open_b_line, computed);
                    }
                } else if tok_idx > open_b && tok_idx < close_b && tok_line > open_b_line {
                    let orig_open = self.orig_cols[open_b_line];
                    if orig_tok_cols > orig_open {
                        return (orig_tok_cols as isize + self.line_delta(open_b_line, computed))
                            .max(0) as usize;
                    }
                    let base = if open_b_starts_line {
                        self.line_target(open_b_line, computed)
                    } else {
                        cols
                    };
                    return base + unit;
                }
            }

            // -----------------------------------------------------------------
            // 6. Multiline delimited lists: `(...)` and `[...]`
            // -----------------------------------------------------------------
            if matches!(
                kind,
                SyntaxKind::ParameterList
                    | SyntaxKind::ArgumentList
                    | SyntaxKind::ParenthesizedExpression
                    | SyntaxKind::TupleExpression
                    | SyntaxKind::TupleType
            ) && let Some((open_p, close_p)) =
                cst.delim_pair(node_id, SyntaxKind::OpenParen, SyntaxKind::CloseParen)
                && tok_idx > open_p
                && tok_idx < close_p
            {
                let open_line = line_map.line_of(cst.tokens[open_p].token.range.start);
                let child_start_line = next_child_on_path
                    .map(|cid| first_token_line(cst, line_map, cid))
                    .unwrap_or(tok_line);
                if child_start_line > open_line && !cont_lines.contains(&open_line) {
                    cols += unit;
                    cont_lines.push(open_line);
                }
            }

            if matches!(
                kind,
                SyntaxKind::BracketedArgumentList
                    | SyntaxKind::BracketedParameterList
                    | SyntaxKind::AttributeList
            ) && let Some((open_b, close_b)) =
                cst.delim_pair(node_id, SyntaxKind::OpenBracket, SyntaxKind::CloseBracket)
                && tok_idx > open_b
                && tok_idx < close_b
            {
                let open_line = line_map.line_of(cst.tokens[open_b].token.range.start);
                let child_start_line = next_child_on_path
                    .map(|cid| first_token_line(cst, line_map, cid))
                    .unwrap_or(tok_line);
                if child_start_line > open_line && !cont_lines.contains(&open_line) {
                    cols += unit;
                    cont_lines.push(open_line);
                }
            }

            // -----------------------------------------------------------------
            // 7. Multiline header clauses (`where T : ...`, `: base(...)`, `: Base`)
            // -----------------------------------------------------------------
            if matches!(
                kind,
                SyntaxKind::TypeParameterConstraintClause
                    | SyntaxKind::ConstructorInitializer
                    | SyntaxKind::BaseList
            ) && let Some(parent_id) = node.parent
            {
                let parent_line = declaration_header_line(cst, line_map, parent_id);
                // A brace construct with one of Roslyn's alignment blocks (an initializer, an
                // anonymous type, a switch expression, a lambda body) opened on the header
                // line (`: base(new() {`, K&R) is indented from that line's first token, not
                // as a continuation of the clause.
                let aligned_on_header = || {
                    path[pos + 1..].iter().any(|&id| {
                        let k = cst.nodes[id].kind;
                        let aligned = matches!(
                            k,
                            SyntaxKind::InitializerExpression
                                | SyntaxKind::AnonymousObjectCreationExpression
                                | SyntaxKind::SwitchExpression
                        ) || is_lambda_body_block(cst, id);
                        aligned
                            && cst.brace_pair(id).is_some_and(|(open, close)| {
                                tok_idx > open
                                    && tok_idx <= close
                                    && line_map.line_of(cst.tokens[open].token.range.start)
                                        == parent_line
                            })
                    })
                };
                if tok_line > parent_line
                    && !cont_lines.contains(&parent_line)
                    && !aligned_on_header()
                {
                    cols += unit;
                    cont_lines.push(parent_line);
                }
            }

            // -----------------------------------------------------------------
            // 7b. QueryExpression (`from ... where ... select ...`): align clauses with `from`
            // -----------------------------------------------------------------
            if kind == SyntaxKind::QueryExpression
                && let Some(clause_id) = next_child_on_path
                && cst.nodes[clause_id].kind == SyntaxKind::QueryClause
                && tok_idx == cst.nodes[clause_id].first_tok
            {
                let from_tok = node.first_tok;
                if from_tok < tok_idx && from_tok < cst.tokens.len() {
                    let from_offset = cst.tokens[from_tok].token.range.start;
                    let from_line = line_map.line_of(from_offset);
                    if tok_line > from_line {
                        let from_orig_col = visual_col_at(
                            line_map.line_content(from_line),
                            from_offset.saturating_sub(line_map.starts[from_line]),
                            options.tab_width,
                        );
                        let into = cst.tokens[tok_idx].token.text == "into";
                        // The alignment block is relative to the column `from` has when the
                        // clause's line operation runs: a `from` moved by its own line
                        // operation (a nested query) has moved already, even in a declaration
                        // whose suppressed spacing (`csharp_space_around_declaration_statements
                        // = ignore`) stops anchor and base token deltas.
                        // The shift the last pass gives the innermost statement around the
                        // query, in a lambda body, after the anchors (`late_lambda_shift`).
                        let stmt_late = || {
                            let stmt = *path[..pos]
                                .iter()
                                .rev()
                                .find(|&&id| cst.nodes[id].kind.is_statement())?;
                            let stmt_line = first_token_line(cst, line_map, stmt);
                            let suppressed = self.suppress_deltas.replace(false);
                            let late = self.late_lambda_shift(stmt_line, path, computed, false);
                            self.suppress_deltas.set(suppressed);
                            Some((stmt_line, late?))
                        };
                        let delta = if self.suppress_deltas.get() && !into {
                            // (Where `from` itself is no moved line but its statement's line
                            // is, at the column that line has before the last pass: no base
                            // token delta reaches the clause then.)
                            let late = (self.first_tok_on_line[from_line] != Some(from_tok))
                                .then(stmt_late)
                                .flatten()
                                .filter(|&(stmt_line, _)| stmt_line == from_line)
                                .map_or(0, |(_, late)| late);
                            self.line_target(from_line, computed) as isize
                                - self.orig_cols[from_line] as isize
                                - late
                        } else if into
                            && let Some(delta) = path[..pos]
                                .iter()
                                .rev()
                                .find(|&&id| cst.nodes[id].kind == SyntaxKind::QueryClause)
                                .and_then(|&clause| {
                                    let first = cst.nodes[clause].first_tok;
                                    let line = line_map.line_of(cst.tokens[first].token.range.start);
                                    (self.first_tok_on_line[line] == Some(first)
                                        && !self.suppress_deltas.get())
                                        .then(|| self.line_first_pass_delta(line, 0))
                                        .flatten()
                                        .filter(|&delta| delta != 0)
                                })
                        {
                            // (`into` in a query nested in an outer clause is anchored to
                            // that clause: it moves by the clause's first-pass delta.)
                            delta
                        } else if into
                            && let Some(anchor) = path[..pos].iter().rev().find_map(|&id| {
                                let k = cst.nodes[id].kind;
                                (k == SyntaxKind::QueryClause
                                    || k == SyntaxKind::LambdaExpression
                                    || is_continuation_anchor(k))
                                .then(|| first_token_line(cst, line_map, id))
                            })
                        {
                            // (A continuation has no line operation: it moves with the
                            // innermost anchor around the query, an enclosing query clause,
                            // lambda or statement, by the delta that anchor's line has in
                            // the anchor phase; the last pass does not move it again.)
                            self.anchor_phase_delta(anchor, computed)
                        } else if !into
                            && self.anchored_line(from_line)
                            && let Some(late) = self.outer_block_shift(&path[..pos], tok_idx, computed)
                        {
                            // (The clause's line operation runs in the first pass, from the
                            // column `from` has then: its line, left to its anchor, has not
                            // moved yet. The last pass takes the relative blocks in start
                            // order, so an outer lambda body or initializer whose base moved
                            // shifts the clause before the query's own alignment block can.)
                            late
                        } else if !into
                            && let Some(first) = self.first_tok_on_line[from_line]
                            && (first..from_tok)
                                .all(|t| cst.tokens[t].token.kind == SyntaxKind::OpenParen)
                            && !follows_nested_query_in(cst, first)
                            && let Some((stmt_line, late)) = stmt_late()
                            && stmt_line != from_line
                        {
                            // A `from` starting a continuation line of the statement (or
                            // only after `(`s) has no line operation: the clause is placed
                            // at its original column, and the last pass shifts the clause
                            // with an outer lambda body before `from`'s own anchor delta can
                            // reach it (the clause is then a moved line).
                            late
                        } else {
                            self.line_delta(from_line, computed)
                        };
                        // A query continuation (`into g`) keeps its column, shifted with
                        // the query's first line, like Roslyn.
                        let col = if into {
                            self.orig_cols[tok_line]
                        } else {
                            from_orig_col
                        };
                        return (col as isize + delta).max(0) as usize;
                    }
                }
            }

            // The expression of a `from` clause (`QueryExpressionFormattingRule`'s indent
            // block on `from x in <expr>`, relative to `from`): when it starts its own line,
            // one level past `from` (a nested query, `from c in\n    from b in cs ...`).
            // Only a nested query gets that line: `GetAdjustNewLinesOperation` gives the pair
            // `in` / expression a line operation only when `IsNestedQueryExpression` (the
            // expression is a query expression itself); any other expression on its own line
            // (`(`, `db.Parent`, a call) just follows the clause's anchor.
            if kind == SyntaxKind::QueryClause
                && cst.tokens[node.first_tok].token.text == "from"
                && let Some(expr_id) = next_child_on_path
                && cst.nodes[expr_id].kind == SyntaxKind::QueryExpression
                && tok_idx == cst.nodes[expr_id].first_tok
                && tok_idx > node.first_tok
                && cst.tokens[tok_idx - 1].token.text == "in"
            {
                let from_tok = node.first_tok;
                let from_offset = cst.tokens[from_tok].token.range.start;
                let from_line = line_map.line_of(from_offset);
                if tok_line > from_line {
                    let from_cols = if self.first_tok_on_line[from_line] == Some(from_tok)
                        && !self.suppress_deltas.get()
                        && self.anchored_line(from_line)
                        && let Some(late) = self.outer_block_shift(&path[..pos], tok_idx, computed)
                    {
                        // (A `from` left to its anchor is still at its original column in
                        // the first pass, and the last pass takes the relative blocks in start
                        // order: an outer lambda body whose base moved shifts the nested query
                        // before the `from` clause's own block can.)
                        (self.orig_cols[from_line] as isize + late).max(0) as usize
                    } else if self.first_tok_on_line[from_line] == Some(from_tok) {
                        self.line_target(from_line, computed)
                    } else {
                        let from_orig_col = visual_col_at(
                            line_map.line_content(from_line),
                            from_offset - line_map.starts[from_line],
                            options.tab_width,
                        );
                        // (The column `from` has by then: its line has moved by its own line
                        // operation even where suppressed spacing stops anchor deltas.)
                        let delta = if self.suppress_deltas.get() {
                            self.line_target(from_line, computed) as isize
                                - self.orig_cols[from_line] as isize
                        } else {
                            self.line_delta(from_line, computed)
                        };
                        (from_orig_col as isize + delta).max(0) as usize
                    };
                    return from_cols + unit;
                }
            }

            // A line continuing a query clause that starts its own line shifts with that
            // clause (`from o in xs.Where(...)\n      .OrderBy(...)`), like Roslyn.
            if kind == SyntaxKind::QueryExpression
                && let Some(clause_id) = next_child_on_path
                && cst.nodes[clause_id].kind == SyntaxKind::QueryClause
                && tok_idx != cst.nodes[clause_id].first_tok
                && path[pos + 1..]
                    .iter()
                    .find(|&&id| {
                        matches!(
                            cst.nodes[id].kind,
                            SyntaxKind::Block
                                | SyntaxKind::InitializerExpression
                                | SyntaxKind::AnonymousObjectCreationExpression
                                | SyntaxKind::SwitchExpression
                                | SyntaxKind::QueryExpression
                        )
                    })
                    .is_none_or(|&id| {
                        // The `{` of a lambda block in the clause shifts with it too (it is
                        // anchored; its `}` has a line operation, placed from the `{`).
                        (cst.nodes[id].kind == SyntaxKind::Block
                            && cst.parent_kind(id) == Some(SyntaxKind::LambdaExpression)
                            && cst.brace_pair(id).is_some_and(|(open, _)| tok_idx == open))
                            // So does the first `from` of a nested query (`join e in (\n
                            // from e2 ...`): it has no line operation
                            // (`IsFirstFromKeywordInExpression`), only the clause's anchor,
                            // unless it follows a `from` clause's `in` directly
                            // (`IsNestedQueryExpression`, handled with that clause).
                            || (cst.nodes[id].kind == SyntaxKind::QueryExpression
                                && tok_idx == cst.nodes[id].first_tok
                                && !follows_nested_query_in(cst, tok_idx))
                    })
            {
                let clause_first = cst.nodes[clause_id].first_tok;
                let clause_line = line_map.line_of(cst.tokens[clause_first].token.range.start);
                let from_line = first_token_line(cst, line_map, node_id);
                if clause_line > from_line
                    && clause_line < tok_line
                    && self.first_tok_on_line[clause_line] == Some(clause_first)
                {
                    // Roslyn anchors the line to the clause before the query's `from` line
                    // is shifted with its own anchor: a clause aligned with a `from` that
                    // starts its line moves to the original column of `from` first, so the
                    // line keeps that shift; the later move of `from` (and of the clause
                    // with it, `ApplyBaseTokenIndentationChangesFromTo`) does not reach
                    // it.
                    let from_tok = node.first_tok;
                    // (When that first shift is zero, the line is not recorded as moved
                    // and the later move reaches it.)
                    // (In a declaration whose spacing is suppressed,
                    // `csharp_space_around_declaration_statements = ignore`, the anchor does
                    // not apply: the line stays.)
                    let delta = if self.suppress_deltas.get() {
                        0
                    } else if self.first_tok_on_line[from_line] == Some(from_tok)
                        && cst.tokens[clause_first].token.text != "into"
                        && self.orig_cols[from_line] != self.orig_cols[clause_line]
                    {
                        self.orig_cols[from_line] as isize - self.orig_cols[clause_line] as isize
                    } else if let Some(delta) = self.query_clause_first_pass_delta(clause_line) {
                        delta
                    } else {
                        // (The clause's delta in the anchor phase: an outer lambda body may
                        // shift the clause's line after, but not this line, already moved.)
                        self.anchor_phase_delta(clause_line, computed)
                    };
                    return (orig_tok_cols as isize + delta).max(0) as usize;
                }
            }

            // -----------------------------------------------------------------
            // 8. Record active statement / member declaration / initializer-item / attribute anchor line
            // -----------------------------------------------------------------
            if active_stmt_anchor_line.is_none() {
                if kind == SyntaxKind::AttributeList {
                    active_stmt_anchor_line = Some(first_token_line(cst, line_map, node_id));
                } else if cst.parent_kind(node_id) == Some(SyntaxKind::InitializerExpression) {
                    let item_line = first_token_line(cst, line_map, node_id);
                    active_stmt_anchor_line = Some(item_line);
                    // An initializer item is no anchor for Roslyn
                    // (`AnchorIndentationFormattingRule`): its continuation lines keep their
                    // place relative to the innermost enclosing anchor, a lambda, a query
                    // clause (`QueryExpressionFormattingRule` anchors each one to its first
                    // token) or the statement or member.
                    item_outer_anchor_line = if item_line < tok_line {
                        path[..pos].iter().rev().find_map(|&id| {
                            let k = cst.nodes[id].kind;
                            if k == SyntaxKind::LambdaExpression || k == SyntaxKind::QueryClause {
                                Some(first_token_line(cst, line_map, id))
                            } else if is_continuation_anchor(k) {
                                Some(declaration_header_line(cst, line_map, id))
                            } else {
                                None
                            }
                        })
                        .map(|outer| (item_line, outer))
                    } else {
                        None
                    };
                } else if (is_continuation_anchor(kind)
                    // A file-scoped namespace is a member declaration for
                    // `AnchorIndentationFormattingRule`: the continuation lines of its name
                    // keep their place relative to `namespace`. (Its members have their own
                    // anchors.)
                    || (kind == SyntaxKind::FileScopedNamespaceDeclaration
                        && !(node.first_tok..tok_idx).any(|t| {
                            cst.tokens[t].token.kind == SyntaxKind::Semicolon
                                && cst.tokens[t].parent == node_id
                        })))
                    && next_child_on_path
                        .is_none_or(|cid| cst.nodes[cid].kind != SyntaxKind::AttributeList)
                {
                    let header_line = declaration_header_line(cst, line_map, node_id);
                    active_stmt_anchor_line = Some(header_line);
                    // Roslyn's anchor is the declaration's first token, its first attribute's
                    // `[` (`AnchorIndentationFormattingRule`): the continuation lines move with
                    // that line, which may move otherwise than the header (`[A]` kept after a
                    // skipped `}`, or at another column).
                    let first_line = first_token_line(cst, line_map, node_id);
                    if first_line < header_line
                        && self.first_tok_on_line[first_line] == Some(node.first_tok)
                    {
                        anchor_delta_line = Some((header_line, first_line));
                    }
                }
            }
        }

        // ---------------------------------------------------------------------
        // 9. Anchor-relative continuation check for lines continuing a statement /
        //    member declaration (fluent `.Select(...)`, multiline params/args/ops/LINQ/`=>`)
        // ---------------------------------------------------------------------
        if let Some(stmt_line) = active_stmt_anchor_line
            && tok_line > stmt_line
        {
            // (Roslyn's anchor is the declaration's first token: its first attribute's `[`
            // when that starts a line above the header.)
            let delta_line = match anchor_delta_line {
                Some((header, first)) if header == stmt_line => first,
                _ => stmt_line,
            };
            if let Some(delta) = self.joined_clause_header_delta(tok_idx, path, computed) {
                return (orig_tok_cols as isize + delta).max(0) as usize;
            }
            let stmt_delta = match self.joined_anchor_delta(tok_idx, stmt_line, computed) {
                Some(delta) if item_outer_anchor_line.is_none() && anchor_delta_line.is_none() => {
                    delta
                }
                _ => self.anchored_stmt_delta(
                    stmt_line,
                    delta_line,
                    item_outer_anchor_line,
                    tok_idx,
                    path,
                    computed,
                ),
            };

            if is_non_continuation_token(cst, tok_idx) {
                // Closing `)` / `]` on its own line keeps its column relative to the anchor
                // line, like any continuation line (Roslyn leaves `\n);` at column 0 alone).
                if matches!(tok.kind, SyntaxKind::CloseParen | SyntaxKind::CloseBracket) {
                    return (orig_tok_cols as isize + stmt_delta).max(0) as usize;
                }
                return cols;
            }

            // A continuation line keeps its column relative to its anchor line, shifted by the
            // anchor's delta (Roslyn's `AnchorIndentationOperation`), even at column 0:
            // `var a =\n@"text` is left alone when the statement does not move.
            return (orig_tok_cols as isize + stmt_delta).max(0) as usize;
        }

        cols
    }
}

/// Marks in `hole_lines` the lines `start_line + 1..=end_line` of the interpolated string
/// `token` (index `idx`) whose first character is in the expression of a top-level hole
/// (or is its closing brace). Lines that may start inside a nested string or a comment of
/// the expression are left out.
fn mark_hole_lines(
    token: &SyntaxToken,
    idx: usize,
    line_map: &LineMap<'_>,
    start_line: usize,
    end_line: usize,
    hole_lines: &mut [Option<usize>],
) {
    let text = &token.text;
    if !(text.starts_with('$') || text.starts_with("@$")) {
        return;
    }
    let holes = csfmt_syntax::interpolation_holes(text);
    if holes.is_empty() {
        return;
    }
    let base = token.range.start;
    for (line, slot) in hole_lines
        .iter_mut()
        .enumerate()
        .take(end_line + 1)
        .skip(start_line + 1)
    {
        let content = line_map.line_content(line);
        let indent = content.len() - content.trim_start_matches(csfmt_syntax::is_horizontal_whitespace).len();
        if indent == content.len() {
            continue;
        }
        let Some(pos) = (line_map.starts[line] + indent).checked_sub(base) else {
            continue;
        };
        // (Only at the start of a token of the expression: not inside a nested string or
        // a comment.)
        if holes.iter().any(|h| {
            h.start <= pos
                && pos <= h.close
                && (pos == h.close || {
                    let tokens = csfmt_syntax::tokenize(&text[h.start..h.close]);
                    tokens.iter().any(|t| t.range.start == pos - h.start)
                        && !in_frozen_hole_initializer(&tokens, pos - h.start)
                })
        }) {
            *slot = Some(idx);
        }
    }
}

/// Whether offset `pos` of a hole expression (lexed as `tokens`) is strictly inside the
/// braces of an array or collection initializer there (`new[] {`, `new int[3] {`,
/// `new List<int> {` with no `=` among its items): `SuppressFormattingRule` suppresses a
/// multi-line one, so a line starting in it keeps its place.
fn in_frozen_hole_initializer(tokens: &[SyntaxToken], pos: usize) -> bool {
    let tokens: Vec<&SyntaxToken> = tokens
        .iter()
        .filter(|t| !matches!(t.kind, SyntaxKind::Whitespace | SyntaxKind::EndOfLine))
        .collect();
    let mut stack: Vec<usize> = Vec::new();
    for (i, t) in tokens.iter().enumerate() {
        match t.kind {
            SyntaxKind::OpenBrace => stack.push(i),
            SyntaxKind::CloseBrace => {
                let Some(open) = stack.pop() else { continue };
                let (start, end) = (tokens[open].range.start, t.range.start);
                if pos <= start || pos >= end {
                    continue;
                }
                // (After `]` of an array creation's type, or after the type of an object
                // creation, `new T` / `new T(...)`.)
                let creation = open > 0
                    && (tokens[open - 1].kind == SyntaxKind::CloseBracket
                        || tokens[..open]
                            .iter()
                            .rev()
                            .take_while(|p| {
                                !matches!(
                                    p.kind,
                                    SyntaxKind::OpenBrace
                                        | SyntaxKind::CloseBrace
                                        | SyntaxKind::Semicolon
                                        | SyntaxKind::Comma
                                ) && p.text != "=>"
                            })
                            .any(|p| p.text == "new"));
                // (A top-level `=` makes it an object initializer, which is formatted.)
                let mut depth = 0usize;
                let assigns = tokens[open + 1..i].iter().any(|p| {
                    match p.kind {
                        SyntaxKind::OpenBrace | SyntaxKind::OpenParen | SyntaxKind::OpenBracket => {
                            depth += 1
                        }
                        SyntaxKind::CloseBrace | SyntaxKind::CloseParen | SyntaxKind::CloseBracket => {
                            depth = depth.saturating_sub(1)
                        }
                        _ => {}
                    }
                    depth == 0 && p.text == "="
                });
                if creation && !assigns {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// Whether a line holds only whitespace, as C# defines it (Roslyn's `SyntaxFacts.IsWhitespace`
/// also counts `U+001A` and `U+FEFF`, which Rust's `char::is_whitespace` does not).
fn is_blank(content: &str) -> bool {
    content
        .chars()
        .all(|c| c.is_whitespace() || csfmt_syntax::is_horizontal_whitespace(c))
}

pub(crate) fn render_indent(cols: usize, options: &FormatOptions) -> String {
    match options.indent_style {
        IndentStyle::Space => " ".repeat(cols),
        IndentStyle::Tab => {
            let tabs = cols / options.tab_width;
            let rem = cols % options.tab_width;
            let mut s = String::with_capacity(tabs + rem);
            for _ in 0..tabs {
                s.push('\t');
            }
            for _ in 0..rem {
                s.push(' ');
            }
            s
        }
    }
}

/// `x is P` (parsed as a `BinaryExpression` whose operator is `is`).
fn is_is_pattern_expression(cst: &CstIndex<'_>, node_id: usize) -> bool {
    cst.nodes[node_id].kind == SyntaxKind::BinaryExpression
        && cst.nodes[node_id].node.children().iter().any(|child| {
            matches!(child, csfmt_syntax::SyntaxElement::Token(tok) if tok.is_keyword("is"))
        })
}

/// `SyntaxNodeExtensions.IsEmbeddedStatementOwner`: the statements with an embedded statement.
fn is_embedded_statement_owner(kind: SyntaxKind) -> bool {
    (is_control_flow_body_parent(kind) && kind != SyntaxKind::ElseClause)
        || kind == SyntaxKind::LabeledStatement
}

fn is_control_flow_body_parent(kind: SyntaxKind) -> bool {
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

fn is_continuation_anchor(kind: SyntaxKind) -> bool {
    (kind.is_statement() && kind != SyntaxKind::LabeledStatement)
        || kind.is_member_declaration()
        || matches!(
            kind,
            SyntaxKind::UsingDirective
                | SyntaxKind::NamespaceDeclaration
                | SyntaxKind::AccessorDeclaration
                | SyntaxKind::SwitchExpressionArm
        )
}

/// Returns `true` for tokens that sit on their own line at the parent's base level
/// rather than as an indented expression continuation (e.g., closing `)` / `]`, `while` in `do..while`).
fn is_non_continuation_token(cst: &CstIndex<'_>, tok_idx: usize) -> bool {
    let tok = cst.tokens[tok_idx].token;
    let pk = cst.nodes[cst.tokens[tok_idx].parent].kind;

    // Closing `)` or `]` on its own line aligns with its opener's line, not +1.
    if matches!(tok.kind, SyntaxKind::CloseParen | SyntaxKind::CloseBracket) {
        return true;
    }
    // `while (cond);` after `do { ... }`
    if tok.is_keyword("while") && pk == SyntaxKind::DoStatement {
        return true;
    }
    // `else`, `catch`, `finally`
    if (tok.is_keyword("else") && pk == SyntaxKind::ElseClause)
        || (tok.is_keyword("catch") && pk == SyntaxKind::CatchClause)
        || (tok.is_keyword("finally") && pk == SyntaxKind::FinallyClause)
    {
        return true;
    }
    false
}

/// Returns the line of the first non-attribute token of `node_id`.
fn declaration_header_line(cst: &CstIndex<'_>, line_map: &LineMap<'_>, node_id: usize) -> usize {
    let info = &cst.nodes[node_id];
    let mut start_tok = info.first_tok;

    for child_id in cst.direct_child_nodes_iter(node_id) {
        if cst.nodes[child_id].kind == SyntaxKind::AttributeList {
            start_tok = cst.nodes[child_id].last_tok;
        } else {
            break;
        }
    }

    if start_tok < cst.tokens.len() && start_tok < info.last_tok {
        line_map.line_of(cst.tokens[start_tok].token.range.start)
    } else if info.first_tok < cst.tokens.len() {
        line_map.line_of(cst.tokens[info.first_tok].token.range.start)
    } else {
        0
    }
}

fn first_token_line(cst: &CstIndex<'_>, line_map: &LineMap<'_>, node_id: usize) -> usize {
    let first = cst.nodes[node_id].first_tok;
    if first < cst.tokens.len() {
        line_map.line_of(cst.tokens[first].token.range.start)
    } else {
        0
    }
}

/// Returns the start line of the construct that owns the brace container at `path[pos]`.
fn brace_owner_start_line(
    cst: &CstIndex<'_>,
    line_map: &LineMap<'_>,
    path: &[usize],
    pos: usize,
) -> usize {
    let node_id = path[pos];
    let kind = cst.nodes[node_id].kind;
    if matches!(
        kind,
        SyntaxKind::Block | SyntaxKind::AccessorList | SyntaxKind::InitializerExpression
    ) && pos > 0
    {
        let parent_id = path[pos - 1];
        return declaration_header_line(cst, line_map, parent_id);
    }
    declaration_header_line(cst, line_map, node_id)
}

/// Whether Roslyn's `CodeShapeAnalyzer.ShouldFormatMultiLine` asks to format the trivia
/// before token `tok` (the previous token's trailing trivia and `tok`'s leading trivia),
/// which starts its line: when an indentation holds a tab, a line ends with whitespace, a
/// line holds only whitespace (both checked on the original text too, see
/// `OriginalLayout::gap_has_whitespace_before_line_break`), a comment or `#region` starting a line moves, a directive is
/// not at column 0, or a `///` line continuing a documentation comment is not at the column
/// of its first line. The `///` lines of a documentation comment are one trivia that ends
/// with their last line break, so the whitespace after them is never checked.
fn shape_analyzer_formats_gap(
    cst: &CstIndex<'_>,
    tok: usize,
    line_map: &LineMap<'_>,
    line_target_cols: &[Option<usize>],
    options: &FormatOptions,
) -> bool {
    let previous = tok.checked_sub(1).map(|p| cst.tokens[p].token);
    let trivia: Vec<&SyntaxTrivia> = previous
        .into_iter()
        .flat_map(|p| p.trailing_trivia.iter())
        .chain(cst.tokens[tok].token.leading_trivia.iter())
        .collect();
    let col_of = |t: &SyntaxTrivia| {
        let line = line_map.line_of(t.range.start);
        let offset = t.range.start - line_map.starts[line];
        (line, visual_col_at(line_map.line_content(line), offset, options.tab_width))
    };
    // A comment or `#region` that starts a line and moves.
    let moves = |t: &SyntaxTrivia| {
        let (line, col) = col_of(t);
        line_target_cols[line].is_some_and(|target| target != col)
    };
    let mut use_indentation = previous.is_none();
    let mut indentation = 0usize;
    let mut noisy = false;
    let mut trailing_space = false;
    let mut i = 0;
    while i < trivia.len() {
        let t = trivia[i];
        match t.kind {
            SyntaxKind::Whitespace => {
                if !use_indentation || noisy {
                    trailing_space = true;
                } else if t.text.contains('\t') {
                    return true;
                } else {
                    indentation += t.text.chars().count();
                }
            }
            SyntaxKind::EndOfLine => {
                if trailing_space || (indentation > 0 && !noisy) {
                    return true;
                }
                use_indentation = true;
                indentation = 0;
                noisy = false;
            }
            SyntaxKind::XmlDocComment => {
                noisy = true;
                trailing_space = false;
                if use_indentation && moves(t) {
                    return true;
                }
                // The following `///` lines and their line breaks belong to the comment.
                let mut j = i + 1;
                loop {
                    let mut k = j;
                    if trivia.get(k).is_some_and(|t| t.kind == SyntaxKind::EndOfLine) {
                        k += 1;
                    } else {
                        break;
                    }
                    if trivia.get(k).is_some_and(|t| t.kind == SyntaxKind::Whitespace) {
                        k += 1;
                    }
                    match trivia.get(k) {
                        Some(next) if next.kind == SyntaxKind::XmlDocComment => {
                            if col_of(next).1 != indentation {
                                return true;
                            }
                            j = k + 1;
                        }
                        _ => {
                            j += 1;
                            break;
                        }
                    }
                }
                i = j;
                continue;
            }
            SyntaxKind::SingleLineComment | SyntaxKind::MultiLineComment => {
                // Roslyn compares the indentation counted since the last line break trivia
                // with the comment's base indentation. After a documentation comment (whose
                // last line break belongs to it, not to an end-of-line trivia) that is the
                // indentation of the `///` line, not the comment's own column: a comment
                // right below it is left at its column when the `///` line is in place.
                let misplaced = if noisy {
                    let (line, _) = col_of(t);
                    line_target_cols[line].is_some_and(|target| target != indentation)
                } else {
                    moves(t)
                };
                noisy = true;
                trailing_space = false;
                if use_indentation && misplaced {
                    return true;
                }
            }
            SyntaxKind::PreprocessorDirective => {
                let region = matches!(
                    t.text.trim_start_matches('#').split_whitespace().next(),
                    Some("region" | "endregion")
                );
                if !use_indentation || (if region { moves(t) } else { col_of(t).1 != 0 }) {
                    return true;
                }
                // A directive ends with its line break.
                indentation = 0;
                noisy = false;
                trailing_space = false;
                if trivia.get(i + 1).is_some_and(|t| t.kind == SyntaxKind::EndOfLine) {
                    i += 1;
                }
            }
            _ => {
                noisy = true;
                trailing_space = false;
            }
        }
        i += 1;
    }
    false
}

/// What precedes a token line's indentation since the previous token.
#[derive(Clone, Copy, PartialEq, Eq)]
enum IndentGap {
    /// Only whitespace and line breaks.
    Whitespace,
    /// A `///` comment on the line above.
    BelowDocComment,
    /// Comments or directives.
    AfterTrivia,
}

/// Whether the trivia between token `tok_idx` and the one before holds anything but
/// whitespace and line breaks (Roslyn's `ComplexTrivia`).
/// `text` without its trailing horizontal whitespace when `strip` is set.
fn strip_end(text: &str, strip: bool) -> &str {
    if strip {
        text.trim_end_matches(csfmt_syntax::is_horizontal_whitespace)
    } else {
        text
    }
}

pub(crate) fn complex_gap(cst: &CstIndex<'_>, tok_idx: usize) -> bool {
    tok_idx > 0
        && cst.tokens[tok_idx - 1]
            .token
            .trailing_trivia
            .iter()
            .chain(&cst.tokens[tok_idx].token.leading_trivia)
            .any(|t| !matches!(t.kind, SyntaxKind::Whitespace | SyntaxKind::EndOfLine))
}

/// Whether Roslyn leaves a token line's indentation text alone for `target_cols`:
/// - right below a `///` comment with space indentation, when it reaches that column (tab
///   stops), whatever it holds;
/// - after other comments or directives, when it reaches that column and suits the indent
///   style (no tab with spaces; with tabs, no space before a tab and fewer spaces than a
///   tab);
/// - after plain whitespace with tab indentation, when it measures that column and has fewer
///   spaces than a tab (`\t\t \t` stays; `\t    ` becomes `\t\t`).
fn keeps_indentation_text(
    line: &str,
    gap: IndentGap,
    target_cols: usize,
    options: &FormatOptions,
) -> bool {
    let indent_len =
        line.len() - line.trim_start_matches(csfmt_syntax::is_horizontal_whitespace).len();
    let indent = &line[..indent_len];
    let reaches_target = || visual_col_at(line, indent_len, options.tab_width) == target_cols;
    match gap {
        // With tabs Roslyn always formats the trivia before a token that starts a line
        // (`ComplexTrivia.ShouldFormat`), so a doc comment is like any other comment.
        IndentGap::BelowDocComment if options.indent_style == IndentStyle::Space => {
            reaches_target()
        }
        IndentGap::BelowDocComment | IndentGap::AfterTrivia => {
            let suits_style = match options.indent_style {
                IndentStyle::Space => !indent.contains('\t'),
                IndentStyle::Tab => {
                    indent.bytes().all(|b| b == b' ' || b == b'\t')
                        && !indent.contains(" \t")
                        && indent.bytes().filter(|&b| b == b' ').count() < options.tab_width
                }
            };
            suits_style && reaches_target()
        }
        IndentGap::Whitespace => {
            let spaces = indent.bytes().filter(|&b| b == b' ').count();
            options.indent_style == IndentStyle::Tab
                && indent.bytes().all(|b| b == b' ' || b == b'\t')
                && spaces < options.tab_width
                && leading_ws_cols(line, options.tab_width) == target_cols
        }
    }
}

/// A line's indentation as Roslyn measures whitespace between tokens: every tab counts
/// `tab_width` columns, wherever it sits, and other whitespace than spaces none.
fn leading_ws_cols(line: &str, tab_width: usize) -> usize {
    let mut cols = 0;
    for ch in line.chars() {
        match ch {
            ' ' => cols += 1,
            '\t' => cols += tab_width,
            // Other whitespace (U+00A0...) takes no column for Roslyn's measure.
            c if csfmt_syntax::is_horizontal_whitespace(c) => {}
            _ => break,
        }
    }
    cols
}

fn visual_col_at(line: &str, byte_offset: usize, tab_width: usize) -> usize {
    let prefix = line.get(..byte_offset).unwrap_or(line);
    let mut col = 0;
    for ch in prefix.chars() {
        if ch == '\t' {
            col += tab_width - (col % tab_width);
        } else {
            col += 1;
        }
    }
    col
}

/// Returns `true` if the first token of `node_id` has a `#else` or `#elif` preprocessor directive
/// in its leading trivia (meaning it starts an alternate conditional branch rather than a nested body,
/// when every branch is parsed as code).
fn starts_with_else_or_elif_directive(cst: &CstIndex<'_>, node_id: usize) -> bool {
    let first = cst.nodes[node_id].first_tok;
    if first >= cst.tokens.len() {
        return false;
    }
    cst.tokens[first].token.leading_trivia.iter().any(|tr| {
        if tr.kind != SyntaxKind::PreprocessorDirective {
            return false;
        }
        let kw = tr.text.trim_start_matches('#').trim_start();
        kw.starts_with("else") || kw.starts_with("elif")
    })
}

/// Identifies lines inside `#else` / `#elif` branches of mid-construct `#if` directives
/// (where the code token immediately before `#if` did not terminate a statement/block,
/// such as `=>`, `:`, `)`, `?`, `,`, or an operator). For such lines, returns the line
/// number of the pre-`#if` anchor token so indentation preserves its relative offset.
/// Whether `tok_idx` is the first token after the attribute lists of a lambda or of a type
/// parameter: `TokenBasedFormattingRule` gives it a line operation (`] *` on an attribute
/// list that is not a member's, an accessor's or the compilation unit's).
fn follows_lambda_attributes(cst: &CstIndex<'_>, tok_idx: usize) -> bool {
    let Some(prev) = tok_idx.checked_sub(1) else {
        return false;
    };
    if cst.tokens[prev].token.kind != SyntaxKind::CloseBracket {
        return false;
    }
    let attributes = cst.tokens[prev].parent;
    if cst.nodes[attributes].kind != SyntaxKind::AttributeList {
        return false;
    }
    cst.nodes[attributes].parent.is_some_and(|owner| match cst.nodes[owner].kind {
        SyntaxKind::LambdaExpression => tok_idx < cst.nodes[owner].last_tok,
        // (Type parameters have no node of their own: their attributes are in the list.)
        SyntaxKind::TypeParameterList => true,
        _ => false,
    })
}

/// Whether `tok_idx` is inside a parameter with attribute lists that spans several lines,
/// past its first token and before its last: `SuppressFormattingRule` suppresses all
/// formatting from the first `[` to the parameter's last token then, so neither line
/// operations nor anchor deltas move these lines. (The pair ending with the last token is
/// not edge-exclusively inside the suppressed span: anchor deltas still move it.)
fn in_multi_line_attributed_parameter(
    cst: &CstIndex<'_>,
    line_map: &LineMap<'_>,
    tok_idx: usize,
) -> bool {
    let mut node = Some(cst.tokens[tok_idx].parent);
    while let Some(id) = node {
        let n = &cst.nodes[id];
        if n.kind == SyntaxKind::Parameter {
            return tok_idx > n.first_tok
                && tok_idx + 1 < n.last_tok
                && cst.tokens[n.first_tok].token.kind == SyntaxKind::OpenBracket
                && cst.nodes[cst.tokens[n.first_tok].parent].kind == SyntaxKind::AttributeList
                && line_map.line_of(cst.tokens[n.first_tok].token.range.start)
                    < line_map.line_of(cst.tokens[n.last_tok - 1].token.range.start);
        }
        if n.kind.is_statement() || n.kind.is_member_declaration() {
            return false;
        }
        node = n.parent;
    }
    false
}

fn compute_mid_construct_else_anchors(
    cst: &CstIndex<'_>,
    line_map: &LineMap<'_>,
    num_lines: usize,
) -> Vec<Option<usize>> {
    struct IfFrame {
        pre_if_line: Option<usize>,
        mid_construct: bool,
        in_else: bool,
    }

    let mut anchors = vec![None; num_lines];
    let mut stack: Vec<IfFrame> = Vec::new();
    let mut prev_tok_idx: Option<usize> = None;

    let handle_directive = |text: &str, prev_tok: Option<usize>, stack: &mut Vec<IfFrame>| {
        let kw = text.trim_start_matches('#').trim_start();
        if kw.starts_with("if") && !kw.starts_with("ifdef") {
            let (pre_if_line, mid_construct) = match prev_tok {
                Some(idx) => {
                    let t = cst.tokens[idx].token;
                    let pk = cst.nodes[cst.tokens[idx].parent].kind;
                    let terminates = matches!(
                        t.kind,
                        SyntaxKind::Semicolon | SyntaxKind::OpenBrace | SyntaxKind::CloseBrace
                    ) || (t.kind == SyntaxKind::Colon
                        && matches!(pk, SyntaxKind::SwitchLabel | SyntaxKind::LabeledStatement));
                    (Some(line_map.line_of(t.range.start)), !terminates)
                }
                None => (None, false),
            };
            stack.push(IfFrame {
                pre_if_line,
                mid_construct,
                in_else: false,
            });
        } else if kw.starts_with("else") || kw.starts_with("elif") {
            if let Some(top) = stack.last_mut() {
                top.in_else = true;
            }
        } else if kw.starts_with("endif") {
            stack.pop();
        }
    };

    for (tok_idx, entry) in cst.tokens.iter().enumerate() {
        for tr in &entry.token.leading_trivia {
            if tr.kind == SyntaxKind::PreprocessorDirective {
                handle_directive(&tr.text, prev_tok_idx, &mut stack);
            }
        }

        if let Some(anchor_line) = stack
            .iter()
            .rev()
            .find(|f| f.in_else && f.mid_construct)
            .and_then(|f| f.pre_if_line)
        {
            let line = line_map.line_of(entry.token.range.start);
            if anchors[line].is_none() {
                anchors[line] = Some(anchor_line);
            }
        }

        prev_tok_idx = Some(tok_idx);

        for tr in &entry.token.trailing_trivia {
            if tr.kind == SyntaxKind::PreprocessorDirective {
                handle_directive(&tr.text, prev_tok_idx, &mut stack);
            }
        }
    }

    anchors
}

/// `true` for a brace of a collection or array initializer that Roslyn shifts with its
/// statement (with `object_collection_array_initializers = false`) although it keeps the
/// contents: the `{`
/// of `new X() {`, `new[] {`, `new int[] {` and `int[] a = {`, and the `}` of `new int[] {`.
fn reindented_collection_brace(cst: &CstIndex<'_>, tok_idx: usize, options: &FormatOptions) -> bool {
    let node = cst.tokens[tok_idx].parent;
    let Some(parent) = cst.nodes[node].parent else {
        return false;
    };
    if cst.nodes[node].kind != SyntaxKind::InitializerExpression {
        return false;
    }
    let parent_kind = cst.nodes[parent].kind;
    let is_open = cst.tokens[tok_idx].token.kind == SyntaxKind::OpenBrace;
    // The `{` of an array initializer (`int[] a =\n{`) never gets a line operation
    // (`NewLineUserSettingFormattingRule` returns none for `ArrayInitializerExpression`):
    // it is an anchor candidate, moved with its statement or member.
    if is_open
        && tok_idx > 0
        && cst.tokens[tok_idx - 1].token.text == "="
        && matches!(
            parent_kind,
            SyntaxKind::LocalDeclarationStatement
                | SyntaxKind::FieldDeclaration
                | SyntaxKind::PropertyDeclaration
        )
        && is_collection_initializer(cst, node)
    {
        return true;
    }
    if options
        .new_line_before_open_brace
        .object_collection_array_initializers
    {
        return false;
    }
    // Without `object_collection_array_initializers`, the `{` of an initializer assigned in
    // an object initializer (`Items =\n{`, `Obj =\n{ A = 1 }`) has no line operation either.
    if is_open && parent_kind == SyntaxKind::AssignmentExpression {
        return true;
    }
    if !is_collection_initializer(cst, node) {
        return false;
    }
    match cst.tokens[tok_idx].token.kind {
        SyntaxKind::OpenBrace => {
            matches!(
                parent_kind,
                SyntaxKind::ObjectCreationExpression | SyntaxKind::ArrayCreationExpression
            ) || (tok_idx > 0
                && cst.tokens[tok_idx - 1].token.text == "="
                && matches!(
                    parent_kind,
                    SyntaxKind::LocalDeclarationStatement | SyntaxKind::FieldDeclaration
                ))
        }
        SyntaxKind::CloseBrace => {
            parent_kind == SyntaxKind::ArrayCreationExpression && explicit_array_creation(cst, parent)
        }
        _ => false,
    }
}

/// Whether the array creation `node` names its type (`new int[] {`, `new int[32] {`), as
/// opposed to `new[] {`: Roslyn's `ArrayCreationExpression`, with an `ArrayType` (not a
/// `StackAllocArrayCreationExpression`). (csfmt parses the sizes of `new int[32]` as a
/// bracketed argument list after the element type.)
fn explicit_array_creation(cst: &CstIndex<'_>, node: usize) -> bool {
    !cst.tokens[cst.nodes[node].first_tok].token.is_keyword("stackalloc")
        && cst.direct_child_nodes_iter(node).any(|id| {
        matches!(
            cst.nodes[id].kind,
            SyntaxKind::ArrayType | SyntaxKind::BracketedArgumentList
        )
    })
}

/// `true` when the `when` of case label `label` comes before token `tok_idx`.
fn label_when_precedes(cst: &CstIndex<'_>, label: usize, tok_idx: usize) -> bool {
    cst.direct_child_tokens_iter(label)
        .take_while(|&t| t < tok_idx)
        .any(|t| cst.tokens[t].token.is_keyword("when"))
}

/// `true` when the flat pattern of `is_expr` combines patterns with `or`/`and` outside any
/// braces, brackets or parentheses (`x is { A: 1 } or { B: 2 }`).
fn has_top_level_pattern_combinator(cst: &CstIndex<'_>, is_expr: usize) -> bool {
    let mut depth = 0i32;
    cst.direct_child_tokens_iter(is_expr).any(|t| {
        let tok = cst.tokens[t].token;
        match tok.kind {
            SyntaxKind::OpenBrace | SyntaxKind::OpenParen | SyntaxKind::OpenBracket => depth += 1,
            SyntaxKind::CloseBrace | SyntaxKind::CloseParen | SyntaxKind::CloseBracket => {
                depth -= 1;
            }
            _ => {}
        }
        depth == 0
            && tok.kind == SyntaxKind::ContextualKeyword
            && matches!(tok.text.as_str(), "or" | "and")
    })
}

/// Formatted token columns while the indentation pass runs: lines above the current one
/// already have their target column.
/// Whether `QueryExpressionFormattingRule.GetAdjustNewLinesOperation` gives token `idx` a
/// new-line operation: the keyword starting a query clause (`from`, `where`, `let`, `join`,
/// `orderby`, `group` or `select`), except the first `from` of a query expression.
fn query_clause_line_operation(cst: &CstIndex<'_>, idx: usize) -> bool {
    let entry = &cst.tokens[idx];
    if !entry.token.kind.is_keyword()
        || !matches!(
            entry.token.text.as_str(),
            "from" | "where" | "let" | "join" | "orderby" | "group" | "select"
        )
    {
        return false;
    }
    let clause = &cst.nodes[entry.parent];
    if clause.kind != SyntaxKind::QueryClause || clause.first_tok != idx {
        return false;
    }
    let Some(query) = clause.parent else {
        return false;
    };
    cst.nodes[query].kind == SyntaxKind::QueryExpression && cst.nodes[query].first_tok != idx
}

/// Whether `tok` follows the `]` of a member's, accessor's or compilation unit's attribute
/// list: `TokenBasedFormattingRule` gives it a line operation, so a line it starts is placed
/// in the first pass and is no continuation of the declaration starting at `[`.
fn follows_member_attributes(cst: &CstIndex<'_>, tok: usize) -> bool {
    tok.checked_sub(1).is_some_and(|prev| {
        let list = cst.tokens[prev].parent;
        cst.tokens[prev].token.kind == SyntaxKind::CloseBracket
            && cst.nodes[list].kind == SyntaxKind::AttributeList
            && cst.nodes[list].parent.is_some_and(|owner| {
                let kind = cst.nodes[owner].kind;
                kind.is_member_declaration()
                    || matches!(kind, SyntaxKind::AccessorDeclaration | SyntaxKind::CompilationUnit)
            })
    })
}

/// Whether `idx` starts a query expression that is the expression of an outer `from ... in`
/// (`IsNestedQueryExpression`): `QueryExpressionFormattingRule` gives it a line operation.
fn nested_query_start(cst: &CstIndex<'_>, idx: usize) -> bool {
    idx > 0
        && cst.tokens[idx - 1].token.text == "in"
        && cst.tokens[idx - 1].token.kind.is_keyword()
        && {
            let clause = cst.tokens[idx - 1].parent;
            cst.nodes[clause].kind == SyntaxKind::QueryClause
                && cst.tokens[cst.nodes[clause].first_tok].token.text == "from"
                && cst.direct_child_nodes_iter(clause).any(|id| {
                    cst.nodes[id].kind == SyntaxKind::QueryExpression && cst.nodes[id].first_tok == idx
                })
        }
}

/// Whether `TokenBasedFormattingRule.GetAdjustNewLinesOperation` gives token `idx` a new-line
/// operation as a statement of a block or switch section, or a switch section (after the
/// `{`, `;` or `}` before it, or after a switch label's `:`), or as the `}` of a block; or
/// `NewLineUserSettingFormattingRule` as an `else`, `catch` or `finally` keyword that its
/// option puts on a new line.
fn block_statement_line_operation(cst: &CstIndex<'_>, idx: usize, options: &FormatOptions) -> bool {
    let Some(prev) = idx.checked_sub(1) else {
        return false;
    };
    let entry = &cst.tokens[idx];
    let clause = match cst.nodes[entry.parent].kind {
        SyntaxKind::ElseClause => entry.token.is_keyword("else").then_some(options.new_line_before_else),
        SyntaxKind::CatchClause => entry.token.is_keyword("catch").then_some(options.new_line_before_catch),
        SyntaxKind::FinallyClause => {
            entry.token.is_keyword("finally").then_some(options.new_line_before_finally)
        }
        _ => None,
    };
    if let Some(new_line) = clause {
        return new_line && cst.tokens[prev].token.kind == SyntaxKind::CloseBrace;
    }
    // (A section's block `{` after the label gets its new line from
    // `csharp_new_line_before_open_brace`, or none.)
    if cst.tokens[prev].token.kind == SyntaxKind::Colon
        && cst.nodes[cst.tokens[prev].parent].kind == SyntaxKind::SwitchLabel
    {
        return cst.tokens[idx].token.kind != SyntaxKind::OpenBrace;
    }
    if !matches!(
        cst.tokens[prev].token.kind,
        SyntaxKind::OpenBrace | SyntaxKind::Semicolon | SyntaxKind::CloseBrace
    ) {
        return false;
    }
    if entry.token.kind == SyntaxKind::CloseBrace {
        return cst.nodes[entry.parent].kind == SyntaxKind::Block;
    }
    // The outermost node starting at `idx` that is a statement of a block or section.
    let mut node = Some(entry.parent);
    while let Some(id) = node {
        let n = &cst.nodes[id];
        if n.first_tok != idx {
            return false;
        }
        if n.kind == SyntaxKind::SwitchSection {
            return true;
        }
        if n.kind.is_statement()
            && n.parent
                .is_some_and(|p| matches!(cst.nodes[p].kind, SyntaxKind::Block | SyntaxKind::SwitchSection))
        {
            return true;
        }
        node = n.parent;
    }
    false
}

struct FormattedColumns<'c, 'a> {
    cst: &'c CstIndex<'a>,
    line_map: &'c LineMap<'c>,
    line_target_cols: &'c [Option<usize>],
    first_tok_on_line: &'c [Option<usize>],
    tab_width: usize,
}

impl TokenColumns for FormattedColumns<'_, '_> {
    fn column(&self, tok: usize) -> usize {
        let start = self.cst.tokens[tok].token.range.start;
        let line = self.line_map.line_of(start);
        let content = self.line_map.line_content(line);
        let current = visual_col_at(content, start - self.line_map.starts[line], self.tab_width);
        let indent_len =
            content.len() - content.trim_start_matches(csfmt_syntax::is_horizontal_whitespace).len();
        let current_indent = visual_col_at(content, indent_len, self.tab_width);
        let target = self.line_target_cols[line].unwrap_or(current_indent);
        target + current.saturating_sub(current_indent)
    }

    fn first_on_line(&self, tok: usize) -> usize {
        // `TokenStream.FirstTokenOfBaseTokenLine` only looks at the whitespace between
        // tokens: it walks back across a multi-line token (a raw, verbatim or interpolated
        // string) ending on the line, to the first token of the line where that one starts.
        let mut tok = tok;
        loop {
            let start = self.cst.tokens[tok].token.range.start;
            let first = self.first_tok_on_line[self.line_map.line_of(start)].unwrap_or(tok);
            if first == 0 {
                return first;
            }
            let prev = &self.cst.tokens[first - 1].token;
            if prev.range.start < prev.range.end
                && self.line_map.line_of(prev.range.start) < self.line_map.line_of(start)
                && self.line_map.line_of(prev.range.end - 1) == self.line_map.line_of(start)
            {
                tok = first - 1;
                continue;
            }
            return first;
        }
    }
}

/// Whether `node_id` is the leftmost expression of an expression statement (its first token
/// starts the statement) in a block, a switch section or after a label. An embedded statement
/// (`if (x)` then the statement) keeps its indentation.
fn starts_expression_statement(cst: &CstIndex<'_>, node_id: usize) -> bool {
    let first = cst.nodes[node_id].first_tok;
    let mut id = node_id;
    while let Some(parent) = cst.nodes[id].parent {
        if cst.nodes[parent].first_tok != first {
            return false;
        }
        if cst.nodes[parent].kind == SyntaxKind::ExpressionStatement {
            return matches!(
                cst.parent_kind(parent),
                Some(
                    SyntaxKind::Block
                        | SyntaxKind::SwitchSection
                        | SyntaxKind::LabeledStatement
                )
            );
        }
        id = parent;
    }
    false
}

/// Whether `node_id` is an array initializer: the `{ ... }` of an array creation, of a
/// declaration (`int[] a = { 1 }`) or nested in another array initializer.
fn is_array_initializer(cst: &CstIndex<'_>, node_id: usize) -> bool {
    cst.nodes[node_id].kind == SyntaxKind::InitializerExpression
        && match cst.nodes[node_id].parent {
            Some(parent) => match cst.nodes[parent].kind {
                SyntaxKind::ArrayCreationExpression
                | SyntaxKind::LocalDeclarationStatement
                | SyntaxKind::FieldDeclaration => true,
                SyntaxKind::InitializerExpression => is_array_initializer(cst, parent),
                _ => false,
            },
            None => false,
        }
}

/// The brace pair of `node_id`, also when its `}` is missing ([`CstIndex::unclosed_brace`]):
/// then the second index is the token after the node, which the pair does not hold.
pub(crate) fn brace_pair_or_unclosed(cst: &CstIndex<'_>, node_id: usize) -> Option<(usize, usize)> {
    cst.brace_pair(node_id).or_else(|| {
        let open = cst.unclosed_brace(node_id)?;
        // An array initializer whose `}` is missing leaves its contents where the enclosing
        // constructs put them (verified with `dotnet format`), unlike an object or collection
        // initializer.
        if is_array_initializer(cst, node_id) {
            return None;
        }
        matches!(
            cst.nodes[node_id].kind,
            SyntaxKind::NamespaceDeclaration
                | SyntaxKind::ClassDeclaration
                | SyntaxKind::StructDeclaration
                | SyntaxKind::UnionDeclaration
                | SyntaxKind::RecordDeclaration
                | SyntaxKind::InterfaceDeclaration
                | SyntaxKind::EnumDeclaration
                | SyntaxKind::ExtensionDeclaration
                | SyntaxKind::AccessorList
                | SyntaxKind::Block
                | SyntaxKind::SwitchStatement
                | SyntaxKind::AnonymousObjectCreationExpression
                | SyntaxKind::InitializerExpression
                | SyntaxKind::SwitchExpression
        )
        .then_some((open, cst.nodes[node_id].last_tok))
    })
}

/// Brace containers whose braces Roslyn makes an alignment block relative to the first token
/// on the line of `{` itself (`AddAlignmentBlockOperationRelativeToFirstTokenOnBaseTokenLine`):
/// a switch expression and the block of an anonymous method (a lambda's block too, whose
/// braces `csharp_indent_braces` leaves alone). With indented braces, the contents and `}`
/// are one level past the indented `{`.
fn braces_align_with_open_brace_line(cst: &CstIndex<'_>, node_id: usize) -> bool {
    match cst.nodes[node_id].kind {
        SyntaxKind::SwitchExpression => true,
        SyntaxKind::Block => cst.nodes[node_id]
            .parent
            .is_some_and(|p| cst.nodes[p].kind == SyntaxKind::LambdaExpression),
        _ => false,
    }
}

/// `IsLambdaBodyBlock`: the block of a lambda (not of an anonymous method).
pub(crate) fn is_lambda_body_block(cst: &CstIndex<'_>, node_id: usize) -> bool {
    cst.nodes[node_id].kind == SyntaxKind::Block
        && cst.nodes[node_id].parent.is_some_and(|p| {
            cst.nodes[p].kind == SyntaxKind::LambdaExpression
                && !cst
                    .direct_child_tokens_iter(p)
                    .any(|t| cst.tokens[t].token.is_keyword("delegate"))
        })
}

/// Whether `tok` is the first token of a switch expression arm.
fn starts_switch_arm(cst: &CstIndex<'_>, tok: usize) -> bool {
    tok.checked_sub(1).is_some_and(|prev| {
        matches!(cst.tokens[prev].token.kind, SyntaxKind::OpenBrace | SyntaxKind::Comma)
            && cst.nodes[cst.tokens[prev].parent].kind == SyntaxKind::SwitchExpression
    })
}

/// Whether token `tok` is the first token of a statement or member (which gets a line
/// operation when it starts a line).
fn starts_statement_or_member(cst: &CstIndex<'_>, tok: usize) -> bool {
    let mut node = Some(cst.tokens[tok].parent);
    while let Some(id) = node {
        let n = &cst.nodes[id];
        if n.first_tok != tok {
            return false;
        }
        if n.kind.is_statement() || is_continuation_anchor(n.kind) {
            return true;
        }
        node = n.parent;
    }
    false
}

/// Whether token `tok` is the first `from` of a query expression.
fn is_first_from_of_query(cst: &CstIndex<'_>, tok: usize) -> bool {
    let clause = cst.tokens[tok].parent;
    cst.nodes[clause].kind == SyntaxKind::QueryClause
        && cst.nodes[clause].first_tok == tok
        && cst.nodes[clause]
            .parent
            .is_some_and(|q| cst.nodes[q].kind == SyntaxKind::QueryExpression && cst.nodes[q].first_tok == tok)
}

/// Whether token `tok` starts a query clause that
/// `QueryExpressionFormattingRule.GetAdjustNewLinesOperation` gives a line operation: every
/// clause but the query's first `from` and a continuation's `into`.
fn is_query_clause_line_op(cst: &CstIndex<'_>, tok: usize) -> bool {
    let clause = cst.tokens[tok].parent;
    cst.nodes[clause].kind == SyntaxKind::QueryClause
        && cst.nodes[clause].first_tok == tok
        && cst.tokens[tok].token.text != "into"
        && cst.nodes[clause]
            .parent
            .is_some_and(|q| cst.nodes[q].first_tok != tok)
}

/// Whether token `tok`, the first `from` of a query, directly follows the `in` of an outer
/// `from` clause (`IsNestedQueryExpression`): only then does the pair get a line operation
/// (`QueryExpressionFormattingRule.GetAdjustNewLinesOperation`); any other query's first `from`
/// has none (`IsFirstFromKeywordInExpression`).
fn follows_nested_query_in(cst: &CstIndex<'_>, tok: usize) -> bool {
    tok > 0
        && cst.tokens[tok - 1].token.text == "in"
        && cst.nodes[cst.tokens[tok - 1].parent].kind == SyntaxKind::QueryClause
        && cst.tokens[cst.nodes[cst.tokens[tok - 1].parent].first_tok].token.text == "from"
}

/// Whether token `tok` (first on its line) follows the `}` of a lambda or anonymous method
/// body and `TokenBasedFormattingRule.GetAdjustNewLinesOperation` gives the pair a line
/// operation (`newlines::breaks_after_close_brace`).
fn follows_lambda_body(cst: &CstIndex<'_>, tok: usize) -> bool {
    let Some(prev) = tok.checked_sub(1) else {
        return false;
    };
    let block = cst.tokens[prev].parent;
    cst.nodes[block].kind == SyntaxKind::Block
        && cst.parent_kind(block) == Some(SyntaxKind::LambdaExpression)
        && crate::newlines::breaks_after_close_brace(cst, prev)
}
