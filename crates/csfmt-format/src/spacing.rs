//! Pass 3: Horizontal token spacing rules over the CST (`csharp_space_*`).

use csfmt_config::{BinaryOperatorSpacing, DeclarationStatementSpacing, FormatOptions};
use csfmt_syntax::{SyntaxElement, SyntaxError, SyntaxKind, SyntaxToken, TextRange};

use crate::TextEdit;
use crate::cst::{
    CstIndex, FrozenInitializers, MissingTokens, SkippedTokens, SuppressedParameters, apply_edits,
    is_collection_initializer, overlaps_any_error,
};
use crate::patterns::{PatternRole, PatternRoles};

/// Roslyn rewrites whitespace between two tokens on one line that it cannot use as it is
/// even where no spacing rule applies (inside a multi-line collection initializer):
/// `TriviaDataFactory.GetWhitespaceOnlyTriviaInfo`. With a tab, the gap becomes the spaces
/// that reach the same column (tab stops, every other character one column); otherwise,
/// with other whitespace than spaces (U+00A0...), it becomes its spaces, at least one.
fn unusable_whitespace_rewrite(
    source: &str,
    prev: &SyntaxToken,
    next: &SyntaxToken,
    tab_width: usize,
) -> Option<TextEdit> {
    let gap = source.get(prev.range.end..next.range.start)?;
    if gap.bytes().all(|b| b == b' ') || !gap.chars().all(csfmt_syntax::is_horizontal_whitespace)
    {
        return None;
    }
    let spaces = if gap.contains('\t') {
        let line_start = source[..prev.range.end].rfind('\n').map_or(0, |p| p + 1);
        let advance = |col: usize, ch: char| {
            if ch == '\t' {
                col + tab_width - col % tab_width
            } else {
                col + 1
            }
        };
        let start = source[line_start..prev.range.end].chars().fold(0, advance);
        gap.chars().fold(start, advance) - start
    } else {
        gap.bytes().filter(|&b| b == b' ').count().max(1)
    };
    Some(TextEdit {
        range: TextRange::new(prev.range.end, next.range.start),
        replacement: " ".repeat(spaces),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpaceAction {
    None,
    Single,
    Preserve,
}

/// Applies all horizontal spacing rules between adjacent tokens on the same line
/// using an already-built `CstIndex`.
pub(crate) fn format_spacing_with_cst(
    source: &str,
    cst: &CstIndex<'_>,
    errors: &[SyntaxError],
    options: &FormatOptions,
) -> String {
    if cst.tokens.len() < 2 {
        return source.to_string();
    }

    let mut edits = Vec::new();
    let frozen = FrozenInitializers::build(cst);
    let roles = PatternRoles::build(cst);
    let wrapped = wrapped_initializer_ranges(cst);
    let missing = MissingTokens::build(cst, errors);
    let skipped = SkippedTokens::build(cst, errors);
    let declarations = suppressed_declaration_gaps(cst, options, false);
    let parameters = SuppressedParameters::build(cst);

    for i in 0..cst.tokens.len() {
        // Roslyn always strips trailing horizontal whitespace immediately after a code token
        // before an end-of-line (without touching trailing whitespace inside comments).
        // (Inside a multi-line collection initializer, Roslyn keeps it when a comment follows.)
        let frozen_before_comment = frozen.freezes_gap_before(i + 1)
            && cst.tokens.get(i + 1).is_some_and(|next| {
                next.token.leading_trivia.iter().any(|t| {
                    matches!(
                        t.kind,
                        SyntaxKind::SingleLineComment | SyntaxKind::MultiLineComment
                    )
                })
            });
        // (Inside a declaration whose spacing is suppressed, Roslyn leaves trivia holding a
        // comment or a directive alone: `ComplexTrivia.ShouldFormat`.)
        let suppressed_complex = (declarations.get(i + 1).copied().unwrap_or(false)
            || parameters.suppresses_gap_before(i + 1))
            && crate::indent::complex_gap(cst, i + 1);
        if !cst.is_in_error_node(i)
            && !frozen_before_comment
            && !suppressed_complex
            && !skipped.keeps_gap_before(i + 1)
        {
            let tok = cst.tokens[i].token;
            let at_eof = i + 1 == cst.tokens.len()
                && cst.eof.is_none_or(|eof| eof.leading_trivia.is_empty());
            if let Some(ws_range) = trailing_eol_whitespace_range(tok, at_eof)
                && !overlaps_any_error(ws_range, errors)
            {
                edits.push(TextEdit {
                    range: ws_range,
                    replacement: String::new(),
                });
            }
        }

        // Whitespace between a block comment and a line break is a trailing whitespace
        // trivia: Roslyn's trivia formatter always removes it (`/* x */   ` -> `/* x */`).
        if !cst.is_in_error_node(i) {
            let tok = cst.tokens[i].token;
            let lists = [
                (&tok.leading_trivia, i),
                (&tok.trailing_trivia, i + 1),
            ];
            for (list, gap_token) in lists {
                if gap_token < cst.tokens.len() && frozen.freezes_gap_before(gap_token) {
                    continue;
                }
                for w in list.windows(3) {
                    if w[0].kind == SyntaxKind::MultiLineComment
                        && w[1].kind == SyntaxKind::Whitespace
                        && w[2].kind == SyntaxKind::EndOfLine
                        && !overlaps_any_error(w[1].range, errors)
                    {
                        edits.push(TextEdit {
                            range: w[1].range,
                            replacement: String::new(),
                        });
                    }
                }
            }
        }

        // csfmt reads `?[` as one token, Roslyn as a `?` followed by the `[` of a bracketed
        // argument list, which takes `BeforeOpenSquareBracket` (`x? [0]`).
        if options.space_before_open_square_brackets {
            let tok = cst.tokens[i].token;
            if tok.kind == SyntaxKind::Operator
                && tok.text == "?["
                && cst.nodes[cst.tokens[i].parent].kind == SyntaxKind::BracketedArgumentList
                && !cst.is_in_error_node(i)
                && !cst.is_in_preprocessor_token_tree(cst.tokens[i].parent)
                && !frozen.freezes_inside(i)
                // (Not inside a declaration whose spacing `ignore` suppresses.)
                && !(declarations[i] && declarations.get(i + 1).copied().unwrap_or(false))
            {
                let at = tok.range.start + 1;
                edits.push(TextEdit {
                    range: TextRange::new(at, at),
                    replacement: " ".to_string(),
                });
            }
        }

        if i + 1 >= cst.tokens.len() {
            continue;
        }
        let j = i + 1;

        // Only adjust spacing between tokens on the same line with no comments/directives between them.
        if !cst.tokens_on_same_line(i, j) || cst.has_comment_or_directive_between(i, j) {
            continue;
        }
        // The `[` opening a multi-line collection expression is still spaced from the token
        // before it (`(char[])[`, `= [`); only the inside of the expression is kept as is.
        if !frozen.is_empty()
            && frozen.freezes_gap_before(j)
            && !(cst.tokens[j].token.kind == SyntaxKind::OpenBracket
                && cst.nodes[cst.tokens[j].parent].kind == SyntaxKind::CollectionExpression
                && frozen.is_outer_delimiter(j))
        {
            if !cst.is_in_error_node(i)
                && !cst.is_in_error_node(j)
                && let Some(edit) =
                    unusable_whitespace_rewrite(source, cst.tokens[i].token, cst.tokens[j].token, options.tab_width)
            {
                edits.push(edit);
            }
            continue;
        }
        if wrapped.iter().any(|&(open, close)| open < j && j <= close) {
            continue;
        }
        if cst.is_in_error_node(i) || cst.is_in_error_node(j) || skipped.keeps_gap_before(j) {
            continue;
        }
        if missing.before(j) {
            if let Some(edit) = expand_tabs_in_kept_gap(source, cst, i, j, options.tab_width) {
                edits.push(edit);
            }
            continue;
        }

        if declarations.get(j).copied().unwrap_or(false) || parameters.suppresses_gap_before(j) {
            if let Some(edit) =
                unusable_whitespace_rewrite(source, cst.tokens[i].token, cst.tokens[j].token, options.tab_width)
            {
                edits.push(edit);
            }
            continue;
        }

        let prev = cst.tokens[i].token;
        let next = cst.tokens[j].token;
        let gap = TextRange::new(prev.range.end, next.range.start);
        if overlaps_any_error(gap, errors) {
            continue;
        }

        let existing = &source[gap.start..gap.end];
        let mut action = desired_spacing(cst, &roles, i, j, existing, options);

        // Safety invariant: never allow `SpaceAction::None` to merge two tokens into a different token.
        if action == SpaceAction::None && would_merge(cst, i, j) {
            action = SpaceAction::Single;
        }

        let replacement = match action {
            SpaceAction::None => "",
            SpaceAction::Single => " ",
            SpaceAction::Preserve => continue,
        };

        if existing != replacement {
            edits.push(TextEdit {
                range: gap,
                replacement: replacement.to_string(),
            });
        }
    }

    apply_edits(source, edits)
}

/// Gaps between two operators where Roslyn removes the space with
/// `csharp_space_around_binary_operators = none` although the lexer then reads other tokens
/// (`SpacingFormattingRule` does not check it): `2 - -b` becomes `2--b`, `c & &d` `c&&d`,
/// `a - --b` `a---b`. The spacing pass keeps one space there (every pass must keep the
/// tokens); the caller joins them once all passes are done.
pub(crate) fn token_changing_operator_joins(
    cst: &CstIndex<'_>,
    errors: &[SyntaxError],
    source: &str,
    options: &FormatOptions,
) -> Vec<TextRange> {
    let mut joins = Vec::new();
    if options.space_around_binary_operators != BinaryOperatorSpacing::None || cst.tokens.len() < 2
    {
        return joins;
    }
    let frozen = FrozenInitializers::build(cst);
    let roles = PatternRoles::build(cst);
    let wrapped = wrapped_initializer_ranges(cst);
    let missing = MissingTokens::build(cst, errors);
    let skipped = SkippedTokens::build(cst, errors);
    // (Not where spacing is suppressed: `ignore`d declarations, multi-line parameters.)
    let declarations = suppressed_declaration_gaps(cst, options, false);
    let parameters = SuppressedParameters::build(cst);
    for i in 0..cst.tokens.len() - 1 {
        let j = i + 1;
        if !(is_binary_or_assignment_operator_token(cst, i)
            || is_binary_or_assignment_operator_token(cst, j))
            || !cst.tokens_on_same_line(i, j)
            || cst.has_comment_or_directive_between(i, j)
            || frozen.freezes_gap_before(j)
            || wrapped.iter().any(|&(open, close)| open < j && j <= close)
            || declarations[j]
            || parameters.suppresses_gap_before(j)
            || cst.is_in_error_node(i)
            || cst.is_in_error_node(j)
            || skipped.keeps_gap_before(j)
            || missing.before(j)
            || !would_merge(cst, i, j)
        {
            continue;
        }
        let gap = TextRange::new(cst.tokens[i].token.range.end, cst.tokens[j].token.range.start);
        if overlaps_any_error(gap, errors) {
            continue;
        }
        let existing = &source[gap.start..gap.end];
        if desired_spacing(cst, &roles, i, j, existing, options) == SpaceAction::None {
            joins.push(gap);
        }
    }
    joins
}

/// Single-line array and collection initializers whose `{` starts a new line after the
/// previous token (`int[] a =\n    {1, 2};`). SuppressFormattingRule suppresses spacing from the
/// token before `{` through `}` when that span is on multiple lines, so Roslyn keeps the
/// spacing inside such an initializer as written (multi-line ones are `FrozenInitializers`).
fn wrapped_initializer_ranges(cst: &CstIndex<'_>) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    for node_id in 0..cst.nodes.len() {
        if cst.nodes[node_id].kind != SyntaxKind::InitializerExpression
            || cst.parent_kind(node_id) == Some(SyntaxKind::InitializerExpression)
            || !(is_collection_initializer(cst, node_id)
                || cst.parent_kind(node_id) == Some(SyntaxKind::AssignmentExpression))
        {
            continue;
        }
        let Some((open, close)) = cst.brace_pair(node_id) else {
            continue;
        };
        if open > 0
            && !cst.tokens_on_same_line(open - 1, open)
            && !cst.has_newline_within(open, close)
        {
            ranges.push((open, close));
        }
    }
    ranges
}

/// Whitespace between tokens `i` and `j` on one line that no space operation touches (here,
/// a gap around a missing token) is still rewritten by Roslyn when it holds a tab:
/// `TriviaDataFactory` makes it a `ModifiedWhitespace` of the spaces the tabs expand to from
/// the original column of token `i`, and `FormattedWhitespace` emits that as spaces.
fn expand_tabs_in_kept_gap(
    source: &str,
    cst: &CstIndex<'_>,
    i: usize,
    j: usize,
    tab_width: usize,
) -> Option<TextEdit> {
    let gap = TextRange::new(cst.tokens[i].token.range.end, cst.tokens[j].token.range.start);
    let text = &source[gap.start..gap.end];
    if !text.contains('\t') || !text.chars().all(csfmt_syntax::is_horizontal_whitespace) {
        return None;
    }
    let tab_width = tab_width.max(1);
    let line_start = source[..gap.start].rfind(['\n', '\r']).map_or(0, |p| p + 1);
    let advance = |col: usize, c: char| if c == '\t' { col + tab_width - col % tab_width } else { col + 1 };
    let start_col = source[line_start..gap.start].chars().fold(0, advance);
    let end_col = text.chars().fold(start_col, advance);
    Some(TextEdit {
        range: gap,
        replacement: " ".repeat(end_col - start_col),
    })
}

/// If `tok`'s trailing trivia contains horizontal whitespace directly preceding an `EndOfLine`
/// (with no comment after the whitespace), returns its byte range so it can be stripped.
fn trailing_eol_whitespace_range(tok: &SyntaxToken, at_eof: bool) -> Option<TextRange> {
    let trivia = &tok.trailing_trivia;
    for (idx, tr) in trivia.iter().enumerate() {
        if tr.kind == SyntaxKind::Whitespace
            && !tr.range.is_empty()
            && match trivia.get(idx + 1) {
                Some(next) => next.kind == SyntaxKind::EndOfLine,
                // Whitespace that ends the file.
                None => at_eof,
            }
            && !trivia[..idx].iter().any(|prev| {
                matches!(
                    prev.kind,
                    SyntaxKind::SingleLineComment
                        | SyntaxKind::MultiLineComment
                        | SyntaxKind::XmlDocComment
                        | SyntaxKind::PreprocessorDirective
                )
            })
        {
            return Some(tr.range);
        }
    }
    None
}

/// Whether token `j` is a `?` right after the `]` of an array type (`x is int[] ? a : b`,
/// `new int[3] ? a : b`). `TokenBasedFormattingRule` ("No space between an array type and ?")
/// gives the pair no space with `ForceSpaces`, which also joins the lines when the `?` starts
/// one, whatever the `?` is (the `?` of a conditional too).
pub(crate) fn question_after_array_type(cst: &CstIndex<'_>, j: usize) -> bool {
    if j == 0 || cst.tokens[j].token.text != "?" {
        return false;
    }
    let i = j - 1;
    if cst.tokens[i].token.kind != SyntaxKind::CloseBracket {
        return false;
    }
    let parent = cst.tokens[i].parent;
    match cst.nodes[parent].kind {
        SyntaxKind::ArrayType => true,
        // csfmt reads the sized rank of `new int[3]` as an argument list of the creation.
        SyntaxKind::BracketedArgumentList => {
            cst.parent_kind(parent) == Some(SyntaxKind::ArrayCreationExpression)
        }
        _ => false,
    }
}

fn desired_spacing(
    cst: &CstIndex<'_>,
    roles: &PatternRoles,
    i: usize,
    j: usize,
    existing: &str,
    options: &FormatOptions,
) -> SpaceAction {
    let prev = cst.tokens[i].token;
    let next = cst.tokens[j].token;
    let prev_parent = cst.tokens[i].parent;
    let next_parent = cst.tokens[j].parent;
    let prev_pk = cst.nodes[prev_parent].kind;
    let next_pk = cst.nodes[next_parent].kind;

    // -------------------------------------------------------------------------
    // 0. Preprocessor `#else`/`#elif` alternate branch `TokenTree`: preserve spacing
    //    because full AST context is unavailable inside inactive branches.
    // -------------------------------------------------------------------------
    if cst.is_in_preprocessor_token_tree(prev_parent)
        || cst.is_in_preprocessor_token_tree(next_parent)
    {
        return SpaceAction::Preserve;
    }

    if let Some(action) = pattern_spacing(roles, prev, next, i, j, options) {
        return action;
    }

    // The calling conventions of a function pointer, `delegate* unmanaged[Cdecl, Thiscall]<`:
    // SpacingFormattingRule spaces them the same way whatever the options (no space around
    // the brackets nor before a comma, one after it).
    let in_conventions = |tok: usize| {
        let list = cst.tokens[tok].parent;
        let list = if cst.nodes[list].kind == SyntaxKind::BracketedArgumentList {
            Some(list)
        } else {
            // (An identifier, in its argument.)
            std::iter::successors(Some(list), |&n| cst.nodes[n].parent)
                .take(3)
                .find(|&n| cst.nodes[n].kind == SyntaxKind::BracketedArgumentList)
        };
        list.is_some_and(|list| is_function_pointer_conventions(cst, list))
    };
    if next.kind == SyntaxKind::OpenBracket && in_conventions(j) {
        return SpaceAction::None;
    }
    if in_conventions(i) && in_conventions(j) {
        return match (prev.kind, next.kind) {
            (SyntaxKind::Comma, _) => SpaceAction::Single,
            _ => SpaceAction::None,
        };
    }

    if question_after_array_type(cst, j) {
        return SpaceAction::None;
    }

    // -------------------------------------------------------------------------
    // 1. Control-flow keyword followed by `(`
    // -------------------------------------------------------------------------
    if next.kind == SyntaxKind::OpenParen
        && prev_parent == next_parent
        && is_control_flow_header_node(next_pk)
        && prev.kind.is_keyword()
        && matches!(
            prev.text.as_str(),
            "if" | "for"
                | "foreach"
                | "while"
                | "switch"
                | "catch"
                | "lock"
                | "using"
                | "fixed"
                | "when"
        )
    {
        return bool_space(options.space_after_keywords_in_control_flow_statements);
    }
    // ("Parent check not needed": after the `when` of a case label or a switch expression
    // arm, the `(` starting its expression takes the option too, `case X when(a || b):`.)
    if next.kind == SyntaxKind::OpenParen
        && prev.kind.is_keyword()
        && prev.text == "when"
        && matches!(
            prev_pk,
            SyntaxKind::SwitchLabel | SyntaxKind::SwitchExpressionArm | SyntaxKind::CatchClause
        )
    {
        return bool_space(options.space_after_keywords_in_control_flow_statements);
    }

    // -------------------------------------------------------------------------
    // 2. Cast expressions: `(Type)x` and `( Type )x`
    // -------------------------------------------------------------------------
    if prev.kind == SyntaxKind::CloseParen
        && prev_pk == SyntaxKind::CastExpression
        && is_descendant_of(cst, next_parent, prev_parent)
    {
        return bool_space(options.space_after_cast);
    }
    // Fallback for complex generic casts like `((IDictionary<string, object>)Wrapped)`
    // that the parser may wrap in a ParenthesizedExpression instead of CastExpression.
    if prev.kind == SyntaxKind::CloseParen
        && existing.is_empty()
        && !options.space_after_cast
        && !is_control_flow_header_node(prev_pk)
        // `operator (int, int)()`: the parameter list of a conversion operator to a tuple type.
        && next_pk != SyntaxKind::ParameterList
        // `f(x)(y)`, `(x as F)()`: the argument list of an invocation takes `AfterMethodCallName`.
        && !(next.kind == SyntaxKind::OpenParen
            && next_pk == SyntaxKind::ArgumentList
            && is_method_call_like(cst.parent_kind(next_parent)))
        // `(int, int)t`: a tuple type is never a cast.
        && prev_pk != SyntaxKind::TupleType
        && matches!(
            next.kind,
            SyntaxKind::Identifier
                | SyntaxKind::OpenParen
                | SyntaxKind::Keyword
                | SyntaxKind::ContextualKeyword
                | SyntaxKind::NumericLiteral
                | SyntaxKind::StringLiteral
                | SyntaxKind::CharLiteral
        )
    {
        return SpaceAction::None;
    }
    if (prev.kind == SyntaxKind::OpenParen && prev_pk == SyntaxKind::CastExpression)
        || (next.kind == SyntaxKind::CloseParen && next_pk == SyntaxKind::CastExpression)
    {
        return bool_space(options.space_between_parentheses.type_casts);
    }

    // -------------------------------------------------------------------------
    // 3. Method/constructor/etc. declaration parameter list `(` ... `)`
    // -------------------------------------------------------------------------
    // The method declaration name rule needs an identifier (or the `>` of a type parameter
    // list) before the `(`: an extension block's `extension(` keeps no space.
    if next.kind == SyntaxKind::OpenParen
        && next_pk == SyntaxKind::ParameterList
        && cst.parent_kind(next_parent) == Some(SyntaxKind::ExtensionDeclaration)
        && prev.is_keyword("extension")
    {
        return SpaceAction::None;
    }
    if next.kind == SyntaxKind::OpenParen
        && next_pk == SyntaxKind::ParameterList
        && is_method_like_decl(cst.parent_kind(next_parent))
    {
        return bool_space(options.space_between_method_declaration_name_and_open_parenthesis);
    }
    // Inside the parentheses, SpacingFormattingRule checks only that the token's parent is a
    // ParameterList (`IsOpenParenInParameterList`), so the parameter lists of lambdas
    // (`(a, b) =>`, `() =>`) and anonymous methods (`delegate (int x)`) follow the declaration
    // options too.
    if prev.kind == SyntaxKind::OpenParen
        && next.kind == SyntaxKind::CloseParen
        && prev_parent == next_parent
        && prev_pk == SyntaxKind::ParameterList
    {
        return bool_space(
            options.space_between_method_declaration_empty_parameter_list_parentheses,
        );
    }
    if (prev.kind == SyntaxKind::OpenParen && prev_pk == SyntaxKind::ParameterList)
        || (next.kind == SyntaxKind::CloseParen && next_pk == SyntaxKind::ParameterList)
    {
        return bool_space(options.space_between_method_declaration_parameter_list_parentheses);
    }

    // -------------------------------------------------------------------------
    // 4. Method call argument list `(` ... `)`
    // -------------------------------------------------------------------------
    // `__makeref(x)`, `__reftype(r)`, `__refvalue(r, int)` are no invocations in Roslyn
    // (MakeRef/RefType/RefValueExpression): no method call option applies and
    // TokenBasedFormattingRule leaves no space before `(` or inside the parentheses.
    if (next.kind == SyntaxKind::OpenParen
        && next_pk == SyntaxKind::ArgumentList
        && is_ref_keyword_argument_list(cst, next_parent))
        || (prev.kind == SyntaxKind::OpenParen
            && prev_pk == SyntaxKind::ArgumentList
            && is_ref_keyword_argument_list(cst, prev_parent))
        || (next.kind == SyntaxKind::CloseParen
            && next_pk == SyntaxKind::ArgumentList
            && is_ref_keyword_argument_list(cst, next_parent))
    {
        return SpaceAction::None;
    }
    if next.kind == SyntaxKind::OpenParen
        && next_pk == SyntaxKind::ArgumentList
        && is_method_call_like(cst.parent_kind(next_parent))
    {
        return bool_space(options.space_between_method_call_name_and_open_parenthesis);
    }
    if prev.kind == SyntaxKind::OpenParen
        && next.kind == SyntaxKind::CloseParen
        && prev_parent == next_parent
        && prev_pk == SyntaxKind::ArgumentList
        && is_method_call_like(cst.parent_kind(prev_parent))
    {
        return bool_space(options.space_between_method_call_empty_parameter_list_parentheses);
    }
    if (prev.kind == SyntaxKind::OpenParen
        && prev_pk == SyntaxKind::ArgumentList
        && is_method_call_like(cst.parent_kind(prev_parent)))
        || (next.kind == SyntaxKind::CloseParen
            && next_pk == SyntaxKind::ArgumentList
            && is_method_call_like(cst.parent_kind(next_parent)))
    {
        return bool_space(options.space_between_method_call_parameter_list_parentheses);
    }
    // `typeof`, `sizeof` and `default` are treated like a method call
    // (`IsFunctionLikeKeywordExpressionKind`), and `nameof(x)` is an invocation in Roslyn.
    if is_function_like_keyword_expression(next_pk) && next_parent == prev_parent {
        if next.kind == SyntaxKind::OpenParen {
            return bool_space(options.space_between_method_call_name_and_open_parenthesis);
        }
        if next.kind == SyntaxKind::CloseParen && prev.kind != SyntaxKind::OpenParen {
            return bool_space(options.space_between_method_call_parameter_list_parentheses);
        }
    }
    if prev.kind == SyntaxKind::OpenParen && is_function_like_keyword_expression(prev_pk) {
        if next.kind == SyntaxKind::CloseParen
            && next_parent == prev_parent
            && prev_pk == SyntaxKind::NameOfExpression
        {
            return bool_space(options.space_between_method_call_empty_parameter_list_parentheses);
        }
        return bool_space(options.space_between_method_call_parameter_list_parentheses);
    }
    if next.kind == SyntaxKind::CloseParen && is_function_like_keyword_expression(next_pk) {
        return bool_space(options.space_between_method_call_parameter_list_parentheses);
    }

    // -------------------------------------------------------------------------
    // 5. Parentheses in expressions, control-flow conditions, and other forms
    // -------------------------------------------------------------------------
    // `checked(x)` / `unchecked(x)` (parsed as a parenthesized expression led by the keyword)
    // is a CheckedExpression in Roslyn: no parenthesis option, TokenBasedFormattingRule
    // leaves no space inside.
    if (prev.kind == SyntaxKind::OpenParen
        && prev_pk == SyntaxKind::ParenthesizedExpression
        && is_checked_expression(cst, prev_parent))
        || (next.kind == SyntaxKind::CloseParen
            && next_pk == SyntaxKind::ParenthesizedExpression
            && is_checked_expression(cst, next_parent))
    {
        return SpaceAction::None;
    }
    if (prev.kind == SyntaxKind::OpenParen && prev_pk == SyntaxKind::ParenthesizedExpression)
        || (next.kind == SyntaxKind::CloseParen && next_pk == SyntaxKind::ParenthesizedExpression)
    {
        if prev.kind == SyntaxKind::OpenParen && next.kind == SyntaxKind::CloseParen {
            return SpaceAction::None;
        }
        return bool_space(options.space_between_parentheses.expressions);
    }
    // `for (;;)`: SpacingFormattingRule gives every token after the `for` keyword of an empty
    // for statement (`IsEmptyForStatement`) its own spacing: `BeforeSemicolonsInForStatement`
    // before the first `;` (and before the second one when that option is set), otherwise
    // `AfterSemicolonsInForStatement`, which also covers `;)` and `)` before the body
    // (`for (;;)x++;` when it is off). `for (int i = 0; ;)` is not empty: its `;)` gets none.
    if prev_pk == SyntaxKind::ForStatement
        && matches!(
            prev.kind,
            SyntaxKind::OpenParen | SyntaxKind::Semicolon | SyntaxKind::CloseParen
        )
        && is_empty_for_statement(cst, prev_parent)
    {
        if next.kind == SyntaxKind::Semicolon
            && (prev.kind != SyntaxKind::Semicolon
                || options.space_before_semicolon_in_for_statement)
        {
            return bool_space(options.space_before_semicolon_in_for_statement);
        }
        return bool_space(options.space_after_semicolon_in_for_statement);
    }
    if (prev.kind == SyntaxKind::OpenParen && is_control_flow_header_node(prev_pk))
        || (next.kind == SyntaxKind::CloseParen && is_control_flow_header_node(next_pk))
    {
        if prev.kind == SyntaxKind::OpenParen && next.kind == SyntaxKind::CloseParen {
            return SpaceAction::None;
        }
        return bool_space(options.space_between_parentheses.control_flow_statements);
    }
    // `checked(`, `unchecked(` and the forms above when they are not parsed as such.
    // Note: `new (T1, T2)[]` has `next_pk == TupleType`, which keeps a space after `new`,
    // whereas `new(...)` (`ArgumentList`) and `where T : new()` (`TypeParameterConstraintClause`) do not.
    if next.kind == SyntaxKind::OpenParen
        && (matches!(
            prev.text.as_str(),
            "typeof" | "nameof" | "sizeof" | "default" | "checked" | "unchecked"
        ) || (prev.is_keyword("new") && next_pk != SyntaxKind::TupleType))
    {
        return SpaceAction::None;
    }
    // Positional pattern `P(1)`: a call would put `(` in its own argument list node.
    if prev.kind == SyntaxKind::Identifier
        && next.kind == SyntaxKind::OpenParen
        && prev_parent == next_parent
        && matches!(
            next_pk,
            SyntaxKind::BinaryExpression
                | SyntaxKind::SwitchExpressionArm
                | SyntaxKind::SwitchLabel
        )
    {
        return SpaceAction::None;
    }
    // `([1], 2)`: no parenthesis rule covers the `(` of a tuple, so the `[` of a collection
    // expression after it takes `BeforeOpenSquareBracket`.
    if prev.kind == SyntaxKind::OpenParen
        && next.kind == SyntaxKind::OpenBracket
        && next_pk == SyntaxKind::CollectionExpression
    {
        return bool_space(options.space_before_open_square_brackets);
    }
    if prev.kind == SyntaxKind::OpenParen || next.kind == SyntaxKind::CloseParen {
        return SpaceAction::None;
    }

    // -------------------------------------------------------------------------
    // 6. Square brackets `[` and `]`
    // -------------------------------------------------------------------------
    // Collection expressions (SpacingFormattingRule's list pattern rules and
    // `HasFormattableBracketParent`): `[` takes `AfterComma` after a comma and one space after
    // anything but `(` / `[`; after those (`[[1]]`; `(` cases reach here only when no
    // parenthesis rule took them) `BeforeOpenSquareBracket`. Inside, `[]` takes
    // `BetweenEmptySquareBrackets` and `[ x ]` `WithinSquareBrackets`.
    if next.kind == SyntaxKind::OpenBracket && next_pk == SyntaxKind::CollectionExpression {
        return match prev.kind {
            SyntaxKind::Comma => bool_space(options.space_after_comma),
            SyntaxKind::OpenParen | SyntaxKind::OpenBracket => {
                bool_space(options.space_before_open_square_brackets)
            }
            _ => SpaceAction::Single,
        };
    }
    if prev.kind == SyntaxKind::OpenBracket && prev_pk == SyntaxKind::CollectionExpression {
        if next.kind == SyntaxKind::CloseBracket && next_parent == prev_parent {
            return bool_space(options.space_between_empty_square_brackets);
        }
        return bool_space(options.space_between_square_brackets);
    }
    if next.kind == SyntaxKind::CloseBracket && next_pk == SyntaxKind::CollectionExpression {
        return bool_space(options.space_between_square_brackets);
    }
    let next_is_index_or_array_bracket = next.kind == SyntaxKind::OpenBracket
        && matches!(
            next_pk,
            SyntaxKind::BracketedArgumentList
                | SyntaxKind::BracketedParameterList
                | SyntaxKind::ArrayType
                | SyntaxKind::ArrayCreationExpression
        );
    let prev_is_index_or_array_bracket = (prev.kind == SyntaxKind::OpenBracket
        || prev.text == "?[")
        && matches!(
            prev_pk,
            SyntaxKind::BracketedArgumentList
                | SyntaxKind::BracketedParameterList
                | SyntaxKind::ArrayType
                | SyntaxKind::ArrayCreationExpression
        );
    let next_is_index_or_array_close = next.kind == SyntaxKind::CloseBracket
        && matches!(
            next_pk,
            SyntaxKind::BracketedArgumentList
                | SyntaxKind::BracketedParameterList
                | SyntaxKind::ArrayType
                | SyntaxKind::ArrayCreationExpression
        );

    // SpacingFormattingRule's "List patterns" branch, ahead of the binary operator one: the
    // `[` of a collection expression takes the after-comma option after a comma and one space
    // after anything but `(` and `[` (`x = [1]` even under `space_around_binary_operators`).
    if next.kind == SyntaxKind::OpenBracket && next_pk == SyntaxKind::CollectionExpression {
        if prev.kind == SyntaxKind::Comma {
            return bool_space(options.space_after_comma);
        }
        if !matches!(prev.kind, SyntaxKind::OpenParen | SyntaxKind::OpenBracket) {
            return SpaceAction::Single;
        }
    }
    if next_is_index_or_array_bracket {
        // Before `[` in `arr[i]`, `int[]`, `new[]`, `this[int i]`, `new int[10]`
        // (but not when `[` starts a dictionary initializer `["k"] = v` after `{` or `,`)
        if !matches!(
            prev.kind,
            SyntaxKind::OpenBrace | SyntaxKind::Comma | SyntaxKind::Colon
        ) {
            return bool_space(options.space_before_open_square_brackets);
        }
    }
    if prev_is_index_or_array_bracket && next_is_index_or_array_close {
        return bool_space(options.space_between_empty_square_brackets);
    }
    // Rank specifier with only commas: `int[,]`, `new int[,]` and the implicitly typed
    // `new[,]`.
    if matches!(
        prev_pk,
        SyntaxKind::ArrayType | SyntaxKind::ArrayCreationExpression
    ) && ((matches!(prev.kind, SyntaxKind::OpenBracket | SyntaxKind::Comma)
        && next.kind == SyntaxKind::Comma)
        || (prev.kind == SyntaxKind::Comma && next.kind == SyntaxKind::CloseBracket))
    {
        let mut k = i;
        while k > 0 && cst.tokens[k].token.kind == SyntaxKind::Comma {
            k -= 1;
        }
        if prev_pk == SyntaxKind::ArrayCreationExpression
            && cst.tokens[k].token.kind == SyntaxKind::OpenBracket
            && k > 0
            && cst.tokens[k - 1].token.is_keyword("new")
        {
            // `new[,]` (ImplicitArrayCreationExpression) has no size expressions: its commas
            // are ordinary bracket commas (`AfterComma`, then `WithinSquareBrackets` next to
            // the brackets).
            if prev.kind == SyntaxKind::Comma && next.kind == SyntaxKind::Comma {
                return bool_space(options.space_after_comma);
            }
            return bool_space(options.space_between_square_brackets);
        }
        // An array rank specifier holds an OmittedArraySizeExpressionToken (zero width) after
        // `[` and after each `,`. SpacingFormattingRule spaces `[`/`,` before such a token by
        // `BetweenEmptySquareBrackets` ("also treat [,] as empty") and excludes commas next to
        // it from the comma options, leaving no space before `,` and `]`.
        return bool_space(options.space_between_empty_square_brackets);
    }
    if prev_is_index_or_array_bracket || next_is_index_or_array_close {
        return bool_space(options.space_between_square_brackets);
    }
    // Adjacent attribute lists on one line are written `[Attr1][Attr2]`.
    if prev.kind == SyntaxKind::CloseBracket
        && prev_pk == SyntaxKind::AttributeList
        && next.kind == SyntaxKind::OpenBracket
        && next_pk == SyntaxKind::AttributeList
    {
        return SpaceAction::None;
    }

    if prev.kind == SyntaxKind::OpenBracket || next.kind == SyntaxKind::CloseBracket {
        return SpaceAction::None;
    }

    // -------------------------------------------------------------------------
    // 7. Dot `.` and member-access / scope operators `?.`, `->`, `::`, `?[`
    // -------------------------------------------------------------------------
    // The `.` of an explicit interface specifier (`void IFoo.Bar()`) is neither a member
    // access nor a qualified name dot (`IsDotInMemberAccessOrQualifiedName`), so the dot
    // options skip it and TokenBasedFormattingRule leaves no space on either side.
    if prev.kind == SyntaxKind::Dot {
        if is_explicit_interface_dot(cst, i) || is_member_binding_dot(cst, i) {
            return SpaceAction::None;
        }
        return bool_space(options.space_after_dot);
    }
    if next.kind == SyntaxKind::Dot {
        if is_explicit_interface_dot(cst, j) || is_member_binding_dot(cst, j) {
            return SpaceAction::None;
        }
        return bool_space(options.space_before_dot);
    }
    if matches!(prev.text.as_str(), "?." | "->" | "::")
        || matches!(next.text.as_str(), "?." | "->" | "::" | "?[")
    {
        return SpaceAction::None;
    }
    // Null-conditional `?` tokenized separately from its `.` / `[` (trivia between them, e.g.
    // `expr?\n    .Member` or `x ? [0]`): Roslyn gives the `?` of a ConditionalAccessExpression
    // no space before it (TokenBasedFormattingRule, "spacing between the identifier and the
    // conditional operator").
    if next.text == "?"
        && cst.tokens.get(j + 1).is_some_and(|t| {
            t.token.kind == SyntaxKind::Dot
                || (t.token.kind == SyntaxKind::OpenBracket
                    && next_pk == SyntaxKind::ElementAccessExpression)
        })
    {
        return SpaceAction::None;
    }

    // -------------------------------------------------------------------------
    // 8. Comma `,`
    // -------------------------------------------------------------------------
    // Unbound generic `Dictionary<,>`
    if prev_pk == SyntaxKind::TypeArgumentList
        && next_pk == SyntaxKind::TypeArgumentList
        && (((prev.text == "<" || prev.kind == SyntaxKind::Comma)
            && next.kind == SyntaxKind::Comma)
            || (prev.kind == SyntaxKind::Comma && next.text == ">"))
    {
        return SpaceAction::None;
    }
    if next.kind == SyntaxKind::Comma {
        if !comma_has_custom_spacing(cst, j) {
            return SpaceAction::None;
        }
        return bool_space(options.space_before_comma);
    }
    if prev.kind == SyntaxKind::Comma {
        // A list pattern or collection expression after any comma: `AfterComma`.
        let next_starts_list = next.kind == SyntaxKind::OpenBracket
            && matches!(
                next_pk,
                SyntaxKind::CollectionExpression
                    | SyntaxKind::BinaryExpression
                    | SyntaxKind::SwitchExpressionArm
                    | SyntaxKind::SwitchLabel
            );
        if !next_starts_list && !comma_has_custom_spacing(cst, i) {
            return SpaceAction::Single;
        }
        return bool_space(options.space_after_comma);
    }

    // -------------------------------------------------------------------------
    // 9. Semicolon `;`
    // -------------------------------------------------------------------------
    if next.kind == SyntaxKind::Semicolon {
        if next_pk == SyntaxKind::ForStatement {
            if prev.kind == SyntaxKind::Semicolon {
                return bool_space(options.space_after_semicolon_in_for_statement);
            }
            return bool_space(options.space_before_semicolon_in_for_statement);
        }
        // `[A] ;`: `SpacingFormattingRule`'s "attribute case ] *" comes before the `;` rule.
        if prev.kind == SyntaxKind::CloseBracket && prev_pk == SyntaxKind::AttributeList {
            return SpaceAction::Single;
        }
        // An empty statement after another statement on the same line (`x = 1; ;`) or as the
        // body of a control statement (`for (...) ;`); not after `else`, `do`, `{` or a label.
        if matches!(prev.kind, SyntaxKind::Semicolon | SyntaxKind::CloseParen)
            && next_pk == SyntaxKind::EmptyStatement
        {
            return SpaceAction::Single;
        }
        return SpaceAction::None;
    }
    if prev.kind == SyntaxKind::Semicolon {
        if prev_pk == SyntaxKind::ForStatement {
            return bool_space(options.space_after_semicolon_in_for_statement);
        }
        return SpaceAction::Single;
    }

    // -------------------------------------------------------------------------
    // 10. Colon `:` (inheritance clause, ternary, labels, named args, etc.)
    // -------------------------------------------------------------------------
    if next.kind == SyntaxKind::Colon {
        return match next_pk {
            SyntaxKind::BaseList => bool_space(options.space_before_colon_in_inheritance_clause),
            SyntaxKind::ConditionalExpression
            | SyntaxKind::ConstructorInitializer
            | SyntaxKind::TypeParameterConstraintClause => SpaceAction::Single,
            _ => SpaceAction::None,
        };
    }
    if prev.kind == SyntaxKind::Colon {
        return match prev_pk {
            SyntaxKind::BaseList => bool_space(options.space_after_colon_in_inheritance_clause),
            _ => SpaceAction::Single,
        };
    }

    // -------------------------------------------------------------------------
    // 11. Generics `<` and `>`
    // -------------------------------------------------------------------------
    // `delegate*<int, void>`: SpacingFormattingRule spaces the inside of a
    // FunctionPointerParameterList by `WithinMethodDeclarationParenthesis`.
    if (prev.text == "<"
        && prev_pk == SyntaxKind::TypeArgumentList
        && is_function_pointer_parameter_list(cst, prev_parent))
        || (next.text == ">"
            && next_pk == SyntaxKind::TypeArgumentList
            && is_function_pointer_parameter_list(cst, next_parent))
    {
        return bool_space(options.space_between_method_declaration_parameter_list_parentheses);
    }
    if next.text == "<"
        && matches!(
            next_pk,
            SyntaxKind::TypeArgumentList | SyntaxKind::TypeParameterList
        )
    {
        return SpaceAction::None;
    }
    if prev.text == "<"
        && matches!(
            prev_pk,
            SyntaxKind::TypeArgumentList | SyntaxKind::TypeParameterList
        )
    {
        return SpaceAction::None;
    }
    if next.text == ">"
        && matches!(
            next_pk,
            SyntaxKind::TypeArgumentList | SyntaxKind::TypeParameterList
        )
    {
        return SpaceAction::None;
    }
    if prev.text == ">"
        && matches!(
            prev_pk,
            SyntaxKind::TypeArgumentList | SyntaxKind::TypeParameterList
        )
        && next.text == "?"
        && next_pk == SyntaxKind::NullableType
    {
        return SpaceAction::None;
    }

    // -------------------------------------------------------------------------
    // 12. Unary, postfix, nullable, pointer, range, destructor operators
    // -------------------------------------------------------------------------
    // Spread element in C# 12 collection expressions: `[.. expr]` (matches Roslyn IDE0055)
    if prev.text == ".."
        && prev_pk == SyntaxKind::PrefixUnaryExpression
        && cst.nodes[prev_parent]
            .parent
            .is_some_and(|gp| cst.nodes[gp].kind == SyntaxKind::CollectionExpression)
    {
        return SpaceAction::Single;
    }
    if prev_pk == SyntaxKind::PrefixUnaryExpression
        && prev.kind == SyntaxKind::Operator
        && i == cst.nodes[prev_parent].first_tok
    {
        return SpaceAction::None;
    }
    if next_pk == SyntaxKind::PostfixUnaryExpression
        && next.kind == SyntaxKind::Operator
        && j + 1 == cst.nodes[next_parent].last_tok
    {
        return SpaceAction::None;
    }
    if next_pk == SyntaxKind::NullableType && next.text == "?" {
        return SpaceAction::None;
    }
    // Nullable reference type constraint `where T : class?`.
    if next.text == "?" && prev.is_keyword("class") {
        return SpaceAction::None;
    }
    if next_pk == SyntaxKind::TokenTree
        && next.text == "*"
        && j + 1 == cst.nodes[next_parent].last_tok
        && cst.nodes[next_parent].node.children().len() == 2
        && (existing.is_empty() || prev.kind == SyntaxKind::Keyword)
    {
        return SpaceAction::None;
    }
    if prev_pk == SyntaxKind::DestructorDeclaration && prev.text == "~" {
        return SpaceAction::None;
    }
    // Range operator `a..b`
    if (prev.text == ".." && prev_pk == SyntaxKind::BinaryExpression)
        || (next.text == ".." && next_pk == SyntaxKind::BinaryExpression)
    {
        return SpaceAction::None;
    }
    // `delegate*<...>` function pointer type
    if prev.is_keyword("delegate") && next.text == "*" && prev_pk == SyntaxKind::GenericName {
        return SpaceAction::None;
    }
    // `operator +(a, b)`
    if prev.is_keyword("operator") && prev_pk == SyntaxKind::OperatorDeclaration {
        return SpaceAction::Single;
    }

    // -------------------------------------------------------------------------
    // 14. Binary & assignment operators (`csharp_space_around_binary_operators`)
    // -------------------------------------------------------------------------
    if is_binary_or_assignment_operator_token(cst, i)
        || is_binary_or_assignment_operator_token(cst, j)
    {
        return match options.space_around_binary_operators {
            BinaryOperatorSpacing::BeforeAndAfter => SpaceAction::Single,
            // "At least one space is required for the `as` & `is` keyword": only those (the
            // `and`/`or` of patterns are spaced in `pattern_spacing`); any other keyword operand
            // (`null`, `typeof`, `new`, `int.MaxValue`) is joined to the operator (`x==null`).
            BinaryOperatorSpacing::None if prev.is_keyword("is")
                || prev.is_keyword("as")
                || next.is_keyword("is")
                || next.is_keyword("as") =>
            {
                SpaceAction::Single
            }
            BinaryOperatorSpacing::None => SpaceAction::None,
            BinaryOperatorSpacing::Ignore => SpaceAction::Preserve,
        };
    }

    // -------------------------------------------------------------------------
    // 15. Braces `{` and `}` on the same line
    // -------------------------------------------------------------------------
    if prev.kind == SyntaxKind::OpenBrace && next.kind == SyntaxKind::CloseBrace {
        return SpaceAction::Single;
    }
    // Complex element initializers inside a multi-line collection initializer (e.g.
    // `{"First", 1}`): Roslyn preserves the compact 0-space form ONLY when both `{` and `}`
    // edges are compact, while asymmetric forms like `{ 1, 2, 3}` normalize to `{ 1, 2, 3 }`.
    // In a one-line collection initializer they are always spaced.
    if prev.kind == SyntaxKind::OpenBrace
        && prev_pk == SyntaxKind::InitializerExpression
        && is_compact_element_of_multi_line_initializer(cst, prev_parent)
    {
        return SpaceAction::None;
    }
    if next.kind == SyntaxKind::CloseBrace
        && next_pk == SyntaxKind::InitializerExpression
        && is_compact_element_of_multi_line_initializer(cst, next_parent)
    {
        return SpaceAction::None;
    }
    if prev.kind == SyntaxKind::OpenBrace {
        return SpaceAction::Single;
    }
    if next.kind == SyntaxKind::CloseBrace {
        return SpaceAction::Single;
    }
    if next.kind == SyntaxKind::OpenBrace {
        return SpaceAction::Single;
    }
    if prev.kind == SyntaxKind::CloseBrace {
        return SpaceAction::Single;
    }

    // -------------------------------------------------------------------------
    // 16. Default: collapse multiple horizontal spaces to a single space
    // -------------------------------------------------------------------------
    SpaceAction::Single
}

/// Spacing around the structural tokens of patterns, in the order of Roslyn's
/// `SpacingFormattingRule`: positional pattern clauses follow the method call options,
/// parenthesized patterns the `expressions` parentheses option, list patterns the square
/// bracket and comma options, relational operators and `and`/`or` the binary operator
/// option, and `not` and the `..` of a slice pattern take one space. Other commas of
/// subpatterns fall to `TokenBasedFormattingRule` (none before, one after).
fn pattern_spacing(
    roles: &PatternRoles,
    prev: &SyntaxToken,
    next: &SyntaxToken,
    i: usize,
    j: usize,
    options: &FormatOptions,
) -> Option<SpaceAction> {
    let p = roles.get(i);
    let n = roles.get(j);
    if p.is_none() && n.is_none() {
        return None;
    }
    // The `{` of a property pattern after the `(` of a positional pattern without a type
    // (`is ( { } a, b)`): `SpacingFormattingRule` has no rule for that `(`, so
    // `NewLineUserSettingFormattingRule`'s `ForceSpaces(1)` before a property pattern's `{`
    // applies when `object_collection_array_initializers` is off.
    if p == Some(PatternRole::PositionalOpen { leading: true })
        && next.kind == SyntaxKind::OpenBrace
        && !options.new_line_before_open_brace.object_collection_array_initializers
    {
        return Some(SpaceAction::Single);
    }
    // Positional pattern clause (`IsOpenParenInArgumentListOrPositionalPattern`): its `(`
    // only when a type precedes it, its `)` always.
    let p_call_open = p == Some(PatternRole::PositionalOpen { leading: false });
    if n == Some(PatternRole::PositionalOpen { leading: false }) {
        return Some(bool_space(
            options.space_between_method_call_name_and_open_parenthesis,
        ));
    }
    if p_call_open && n == Some(PatternRole::PositionalClose) {
        return Some(bool_space(
            options.space_between_method_call_empty_parameter_list_parentheses,
        ));
    }
    if p_call_open || n == Some(PatternRole::PositionalClose) {
        return Some(bool_space(
            options.space_between_method_call_parameter_list_parentheses,
        ));
    }
    // Parenthesized pattern.
    if p == Some(PatternRole::ParenOpen) || n == Some(PatternRole::ParenClose) {
        return Some(bool_space(options.space_between_parentheses.expressions));
    }
    // List pattern brackets.
    if n == Some(PatternRole::ListOpen) {
        if prev.kind == SyntaxKind::Comma {
            return Some(bool_space(options.space_after_comma));
        }
        if !matches!(prev.kind, SyntaxKind::OpenParen | SyntaxKind::OpenBracket) {
            return Some(SpaceAction::Single);
        }
        return Some(bool_space(options.space_before_open_square_brackets));
    }
    if p == Some(PatternRole::ListOpen) && n == Some(PatternRole::ListClose) {
        return Some(bool_space(options.space_between_empty_square_brackets));
    }
    if p == Some(PatternRole::ListOpen) || n == Some(PatternRole::ListClose) {
        return Some(bool_space(options.space_between_square_brackets));
    }
    if p == Some(PatternRole::ListComma) {
        return Some(bool_space(options.space_after_comma));
    }
    if n == Some(PatternRole::ListComma) {
        return Some(bool_space(options.space_before_comma));
    }
    // Relational patterns and pattern combinators use the binary operator spacing.
    let binary = |r: Option<PatternRole>| {
        matches!(r, Some(PatternRole::Relational | PatternRole::Combinator))
    };
    if binary(p) || binary(n) {
        return Some(match options.space_around_binary_operators {
            BinaryOperatorSpacing::BeforeAndAfter => SpaceAction::Single,
            BinaryOperatorSpacing::None => {
                // One space is required next to `is`, `as`, `and` and `or`.
                let keyword = |t: &SyntaxToken| {
                    matches!(t.kind, SyntaxKind::Keyword | SyntaxKind::ContextualKeyword)
                        && matches!(t.text.as_str(), "is" | "as" | "and" | "or")
                };
                if keyword(prev) || keyword(next) {
                    SpaceAction::Single
                } else {
                    SpaceAction::None
                }
            }
            BinaryOperatorSpacing::Ignore => SpaceAction::Preserve,
        });
    }
    // Other subpattern commas: `TokenBasedFormattingRule`.
    if n == Some(PatternRole::SubpatternComma) {
        return Some(SpaceAction::None);
    }
    if p == Some(PatternRole::SubpatternComma) {
        return Some(SpaceAction::Single);
    }
    if matches!(p, Some(PatternRole::Not | PatternRole::Slice)) {
        return Some(SpaceAction::Single);
    }
    None
}

fn is_compact_element_of_multi_line_initializer(cst: &CstIndex<'_>, node_id: usize) -> bool {
    let Some(outer) = cst.nodes[node_id].parent else {
        return false;
    };
    cst.nodes[outer].kind == SyntaxKind::InitializerExpression
        && cst
            .brace_pair(outer)
            .is_some_and(|(open, close)| cst.has_newline_within(open, close))
        && is_compact_brace_initializer(cst, node_id)
}

/// Roslyn's `IsCommaWithCustomSpacing`: the comma options cover the commas of argument,
/// parameter and type argument lists, initializers (anonymous objects included), collection
/// expressions, tuples, deconstructions, brackets and list patterns. Other commas (attribute
/// lists, enum members, type parameters, base and constraint lists, declarators, `for`
/// sections, switch expression arms, property and positional patterns, `orderby`) get
/// TokenBasedFormattingRule's spacing: none before, one after.
fn comma_has_custom_spacing(cst: &CstIndex<'_>, comma: usize) -> bool {
    let parent = cst.tokens[comma].parent;
    if is_ref_keyword_argument_list(cst, parent) {
        return false;
    }
    match cst.nodes[parent].kind {
        SyntaxKind::AttributeList
        | SyntaxKind::EnumDeclaration
        | SyntaxKind::TypeParameterList
        | SyntaxKind::BaseList
        | SyntaxKind::TypeParameterConstraintClause
        | SyntaxKind::FieldDeclaration
        | SyntaxKind::EventDeclaration
        | SyntaxKind::LocalDeclarationStatement
        | SyntaxKind::ForStatement
        | SyntaxKind::UsingStatement
        | SyntaxKind::FixedStatement
        | SyntaxKind::SwitchExpression
        | SyntaxKind::QueryClause => false,
        // Patterns are flat here: only a list pattern's `[` makes its commas custom.
        SyntaxKind::BinaryExpression
        | SyntaxKind::SwitchExpressionArm
        | SyntaxKind::SwitchLabel => {
            let first = cst.nodes[parent].first_tok;
            let mut depth = 0usize;
            for k in (first..comma).rev() {
                match cst.tokens[k].token.kind {
                    SyntaxKind::CloseParen | SyntaxKind::CloseBracket | SyntaxKind::CloseBrace => {
                        depth += 1;
                    }
                    SyntaxKind::OpenParen | SyntaxKind::OpenBracket | SyntaxKind::OpenBrace => {
                        if depth == 0 {
                            return cst.tokens[k].token.kind == SyntaxKind::OpenBracket
                                || is_designation_paren(cst, first, k);
                        }
                        depth -= 1;
                    }
                    _ => {}
                }
            }
            true
        }
        _ => true,
    }
}

/// `true` when the `(` at token `open` starts a parenthesized variable designation inside a
/// flat pattern: `var (a, b)`, or a nested `(b, c)` in `var (a, (b, c))`. Roslyn's
/// `IsCommaWithCustomSpacing` covers the commas of those designations.
fn is_designation_paren(cst: &CstIndex<'_>, first: usize, open: usize) -> bool {
    if open <= first {
        return false;
    }
    let before = &cst.tokens[open - 1].token;
    if before.text == "var" {
        return true;
    }
    if !matches!(before.kind, SyntaxKind::OpenParen | SyntaxKind::Comma) {
        return false;
    }
    // Find the `(` that encloses `open` and check that one.
    let mut depth = 0usize;
    for k in (first..open).rev() {
        match cst.tokens[k].token.kind {
            SyntaxKind::CloseParen | SyntaxKind::CloseBracket | SyntaxKind::CloseBrace => depth += 1,
            SyntaxKind::OpenParen | SyntaxKind::OpenBracket | SyntaxKind::OpenBrace => {
                if depth == 0 {
                    return cst.tokens[k].token.kind == SyntaxKind::OpenParen
                        && is_designation_paren(cst, first, k);
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    false
}

/// `for (;;)`: a for statement with no declaration, initializers, condition or incrementors.
pub(crate) fn is_empty_for_statement(cst: &CstIndex<'_>, for_node: usize) -> bool {
    let first = cst.nodes[for_node].first_tok;
    let kinds = [
        SyntaxKind::OpenParen,
        SyntaxKind::Semicolon,
        SyntaxKind::Semicolon,
        SyntaxKind::CloseParen,
    ];
    kinds.iter().enumerate().all(|(k, &kind)| {
        cst.tokens
            .get(first + 1 + k)
            .is_some_and(|t| t.token.kind == kind && t.parent == for_node)
    })
}

fn bool_space(enabled: bool) -> SpaceAction {
    if enabled {
        SpaceAction::Single
    } else {
        SpaceAction::None
    }
}

fn is_control_flow_header_node(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::IfStatement
            | SyntaxKind::ForStatement
            | SyntaxKind::ForEachStatement
            | SyntaxKind::WhileStatement
            | SyntaxKind::DoStatement
            | SyntaxKind::SwitchStatement
            | SyntaxKind::CatchClause
            | SyntaxKind::UsingStatement
            | SyntaxKind::LockStatement
            | SyntaxKind::FixedStatement
    )
}

fn is_method_like_decl(parent_kind: Option<SyntaxKind>) -> bool {
    matches!(
        parent_kind,
        Some(
            SyntaxKind::MethodDeclaration
                | SyntaxKind::ConstructorDeclaration
                | SyntaxKind::DestructorDeclaration
                | SyntaxKind::LocalFunctionStatement
                | SyntaxKind::DelegateDeclaration
                | SyntaxKind::OperatorDeclaration
                | SyntaxKind::ClassDeclaration
                | SyntaxKind::StructDeclaration
                | SyntaxKind::RecordDeclaration
                | SyntaxKind::InterfaceDeclaration
                | SyntaxKind::ExtensionDeclaration
        )
    )
}

fn is_compact_brace_initializer(cst: &CstIndex<'_>, init_node_id: usize) -> bool {
    let Some((open_idx, close_idx)) = cst.brace_pair(init_node_id) else {
        return false;
    };
    if open_idx + 1 >= close_idx || cst.has_newline_within(open_idx, close_idx) {
        return false;
    }
    let open_end = cst.tokens[open_idx].token.range.end;
    let first_inner_start = cst.tokens[open_idx + 1].token.range.start;
    let last_inner_end = cst.tokens[close_idx - 1].token.range.end;
    let close_start = cst.tokens[close_idx].token.range.start;
    open_end == first_inner_start && last_inner_end == close_start
}

/// `typeof(T)`, `sizeof(T)` (both `TypeOfExpression` here), `default(T)` and `nameof(x)`.
fn is_function_like_keyword_expression(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::TypeOfExpression | SyntaxKind::DefaultExpression | SyntaxKind::NameOfExpression
    )
}

/// Owners of an argument list spaced by the method call options (Roslyn's `ArgumentList` and
/// `AttributeArgumentList`).
fn is_method_call_like(parent_kind: Option<SyntaxKind>) -> bool {
    matches!(
        parent_kind,
        Some(
            SyntaxKind::Attribute
                | SyntaxKind::InvocationExpression
                | SyntaxKind::ObjectCreationExpression
                | SyntaxKind::ConstructorInitializer
                | SyntaxKind::BaseList
        )
    )
}

fn is_descendant_of(cst: &CstIndex<'_>, mut node_id: usize, ancestor: usize) -> bool {
    loop {
        if node_id == ancestor {
            return true;
        }
        match cst.nodes[node_id].parent {
            Some(p) => node_id = p,
            None => return false,
        }
    }
}

fn is_binary_or_assignment_operator_token(cst: &CstIndex<'_>, tok_idx: usize) -> bool {
    let tok = cst.tokens[tok_idx].token;
    let parent = cst.tokens[tok_idx].parent;
    let pk = cst.nodes[parent].kind;
    if tok.kind == SyntaxKind::Keyword {
        // `o as T` is always a binary expression; `o is T` only when the right side is a type
        // (an IsExpression), not a pattern (`o is null`, `o is T t`: IsPatternExpression).
        return pk == SyntaxKind::BinaryExpression
            && (tok.text == "as" || (tok.text == "is" && is_type_test(cst, tok_idx)));
    }
    if tok.kind != SyntaxKind::Operator {
        return false;
    }
    // The `=` of a variable declarator, parameter default or enum member (an EqualsValueClause)
    // is not a binary operator: Roslyn spaces it by TokenBasedFormattingRule's single space.
    match pk {
        SyntaxKind::BinaryExpression => {
            // Exclude `..` (range) and relational patterns inside `is > 0`
            tok.text != ".." && is_direct_infix_operator(cst, tok_idx)
        }
        SyntaxKind::AssignmentExpression => !is_name_equals(cst, parent),
        _ => false,
    }
}

/// `new { A = 1 }` and `[Attr(A = 1)]`: Roslyn parses these as `NameEquals`, not as an
/// assignment, so their `=` gets TokenBasedFormattingRule's single space.
fn is_name_equals(cst: &CstIndex<'_>, assignment: usize) -> bool {
    let Some(p) = cst.nodes[assignment].parent else {
        return false;
    };
    match cst.nodes[p].kind {
        SyntaxKind::InitializerExpression => {
            cst.parent_kind(p) == Some(SyntaxKind::AnonymousObjectCreationExpression)
        }
        SyntaxKind::Argument => cst.nodes[p].parent.is_some_and(|list| {
            cst.nodes[list].kind == SyntaxKind::ArgumentList
                && cst.parent_kind(list) == Some(SyntaxKind::Attribute)
        }),
        _ => false,
    }
}

/// `o is T` where everything after `is` is a single type (Roslyn's IsExpression).
fn is_type_test(cst: &CstIndex<'_>, is_idx: usize) -> bool {
    let parent = cst.tokens[is_idx].parent;
    let is_tok = cst.tokens[is_idx].token;
    let mut rest = cst.nodes[parent]
        .node
        .children()
        .iter()
        .skip_while(|e| !e.as_token().is_some_and(|t| std::ptr::eq(t, is_tok)))
        .skip(1)
        .filter(|e| !e.kind().is_trivia());
    let (Some(rhs), None) = (rest.next(), rest.next()) else {
        return false;
    };
    match rhs {
        SyntaxElement::Token(t) => match t.kind {
            SyntaxKind::Identifier => true,
            SyntaxKind::Keyword => is_predefined_type_keyword(&t.text),
            _ => false,
        },
        SyntaxElement::Node(n) => matches!(
            n.kind(),
            SyntaxKind::GenericName
                | SyntaxKind::QualifiedName
                | SyntaxKind::MemberAccessExpression
                | SyntaxKind::NullableType
                | SyntaxKind::ArrayType
        ),
    }
}

/// Whether the `.` at `tok_idx` ends an explicit interface specifier: the dot of the member
/// name `QualifiedName` of a method, property, event, indexer or operator declaration
/// (`System.IDisposable.Dispose`, `IFoo<T>.P`, `IFoo.this`, `I<C>.operator +`), which the
/// parser builds as `QualifiedName(specifier . name)` right after the member's type. Dots
/// inside the specifier name itself (`System.IDisposable`) are qualified name dots.
fn is_explicit_interface_dot(cst: &CstIndex<'_>, tok_idx: usize) -> bool {
    let qn = cst.tokens[tok_idx].parent;
    if cst.nodes[qn].kind != SyntaxKind::QualifiedName {
        return false;
    }
    let Some(decl) = cst.nodes[qn].parent else {
        return false;
    };
    if !matches!(
        cst.nodes[decl].kind,
        SyntaxKind::MethodDeclaration
            | SyntaxKind::PropertyDeclaration
            | SyntaxKind::EventDeclaration
            | SyntaxKind::IndexerDeclaration
            | SyntaxKind::OperatorDeclaration
    ) {
        return false;
    }
    let (first, last) = (cst.nodes[qn].first_tok, cst.nodes[qn].last_tok);
    // `I<C>.operator +`, `implicit I<C>.operator C`: the specifier ends with its dot.
    if last == tok_idx + 1 {
        return true;
    }
    // Otherwise the name follows the member's type: the token before it belongs to a type
    // node, or is a type written as one token. A qualified name after modifiers, attributes
    // or `event` is the member's type.
    let Some(before) = first.checked_sub(1) else {
        return false;
    };
    let mut owner = cst.tokens[before].parent;
    if owner == decl {
        let tok = cst.tokens[before].token;
        return tok.kind == SyntaxKind::Identifier
            || (tok.kind.is_keyword()
                && (is_predefined_type_keyword(&tok.text)
                    || matches!(tok.text.as_str(), "void" | "dynamic" | "nint" | "nuint")));
    }
    while let Some(p) = cst.nodes[owner].parent {
        if p == decl {
            return cst.nodes[owner].kind != SyntaxKind::AttributeList;
        }
        owner = p;
    }
    false
}

/// The `.` of a conditional access written apart from its `?` (`x?\n    .Member`, `x? .M`):
/// a MemberBindingExpression dot in Roslyn, not a member access one
/// (`IsDotInMemberAccessOrQualifiedName`), so TokenBasedFormattingRule leaves no space on
/// either side whatever the dot options say. (A joined `?.` is a single token here.)
fn is_member_binding_dot(cst: &CstIndex<'_>, tok_idx: usize) -> bool {
    tok_idx > 0 && {
        let q = cst.tokens[tok_idx - 1].token;
        q.kind == SyntaxKind::Operator && q.text == "?"
    }
}

/// The `<...>` of a function pointer type, which the parser builds as a `TypeArgumentList` in
/// a `GenericName` led by `delegate` (`delegate* unmanaged[Cdecl]<int, void>`).
fn is_function_pointer_parameter_list(cst: &CstIndex<'_>, list: usize) -> bool {
    cst.nodes[list].parent.is_some_and(|name| {
        cst.nodes[name].kind == SyntaxKind::GenericName
            && cst.tokens[cst.nodes[name].first_tok].token.is_keyword("delegate")
    })
}

/// The `[...]` of a function pointer's unmanaged calling conventions, which the parser
/// builds as a `BracketedArgumentList` in the `GenericName` led by `delegate`.
fn is_function_pointer_conventions(cst: &CstIndex<'_>, list: usize) -> bool {
    cst.nodes[list].kind == SyntaxKind::BracketedArgumentList
        && cst.nodes[list].parent.is_some_and(|name| {
            cst.nodes[name].kind == SyntaxKind::GenericName
                && cst.tokens[cst.nodes[name].first_tok].token.is_keyword("delegate")
        })
}

/// The parentheses of `__makeref(x)`, `__reftype(r)` or `__refvalue(r, T)`, which the parser
/// builds as the argument list of an invocation.
fn is_ref_keyword_argument_list(cst: &CstIndex<'_>, list: usize) -> bool {
    cst.nodes[list].kind == SyntaxKind::ArgumentList
        && cst.nodes[list].first_tok.checked_sub(1).is_some_and(|k| {
            matches!(
                cst.tokens[k].token.text.as_str(),
                "__makeref" | "__reftype" | "__refvalue"
            )
        })
}

/// A `checked(...)` / `unchecked(...)` expression, which the parser builds as a
/// `ParenthesizedExpression` whose first token is the keyword.
fn is_checked_expression(cst: &CstIndex<'_>, node_id: usize) -> bool {
    let first = cst.tokens[cst.nodes[node_id].first_tok].token;
    first.is_keyword("checked") || first.is_keyword("unchecked")
}

fn is_predefined_type_keyword(text: &str) -> bool {
    matches!(
        text,
        "bool"
            | "byte"
            | "sbyte"
            | "char"
            | "decimal"
            | "double"
            | "float"
            | "int"
            | "uint"
            | "long"
            | "ulong"
            | "short"
            | "ushort"
            | "object"
            | "string"
    )
}

/// Distinguishes infix binary operator in `BinaryExpression` from a relational pattern operator
/// (e.g. `x is > 0` where `>` is inside the pattern after `is`).
fn is_direct_infix_operator(cst: &CstIndex<'_>, tok_idx: usize) -> bool {
    let parent_id = cst.tokens[tok_idx].parent;
    // In `BinaryExpression` (`lhs op rhs`), if the parent has an `is` keyword token earlier,
    // any `<`/`>`/`<=`/`>=` after `is` is a relational pattern, not a binary operator.
    for idx in cst.direct_child_tokens_iter(parent_id) {
        if idx >= tok_idx {
            break;
        }
        if cst.tokens[idx].token.is_keyword("is") {
            return false;
        }
    }
    true
}

/// `csharp_space_around_declaration_statements = ignore`: SpacingFormattingRule's
/// `SuppressVariableDeclaration` suppresses spacing from the first to the last token of every
/// field, event, local declaration statement (using declarations too) and enum member, so every gap inside one (the
/// gap before token `j` for each `true` entry) is kept as written, whatever the other rules
/// say (`new Source {Value = 3}`, `d=>d.Title`, `new []`). Properties, assignments and the
/// declarations of `for`/`using` headers are not suppressed.
///
/// With `pairs`, the entries are instead the token pairs (`j - 1`, `j`) whose whole span lies
/// strictly inside such a declaration, as `IsSpacingSuppressed(pairIndex)` measures them for
/// anchors and indentation deltas: neither the pair after its first token nor the one before
/// its last token (a `;` on its own line still moves with its statement).
pub(crate) fn suppressed_declaration_gaps(
    cst: &CstIndex<'_>,
    options: &FormatOptions,
    pairs: bool,
) -> Vec<bool> {
    let mut suppressed = vec![false; cst.tokens.len()];
    if options.space_around_declaration_statements != DeclarationStatementSpacing::Ignore {
        return suppressed;
    }
    for (id, node) in cst.nodes.iter().enumerate() {
        // A using declaration (`using var x = ...;`, a LocalDeclarationStatement in Roslyn) is
        // a UsingStatement ending with its own `;`.
        let using_declaration = node.kind == SyntaxKind::UsingStatement
            && node.last_tok > node.first_tok
            && cst.tokens[node.last_tok - 1].parent == id
            && cst.tokens[node.last_tok - 1].token.kind == SyntaxKind::Semicolon;
        if using_declaration
            || matches!(
                node.kind,
                SyntaxKind::LocalDeclarationStatement
                    | SyntaxKind::FieldDeclaration
                    | SyntaxKind::EventDeclaration
                    | SyntaxKind::EnumMemberDeclaration
            )
        {
            let (skip, take) = if pairs {
                (node.first_tok + 2, node.last_tok.saturating_sub(1))
            } else {
                (node.first_tok + 1, node.last_tok)
            };
            for gap in suppressed.iter_mut().take(take).skip(skip) {
                *gap = true;
            }
        }
    }
    suppressed
}

/// Returns `true` if removing all whitespace between `i` and `j` would cause the lexer
/// to tokenize them differently (violating token invariance).
fn would_merge(cst: &CstIndex<'_>, i: usize, j: usize) -> bool {
    let prev = cst.tokens[i].token;
    let next = cst.tokens[j].token;

    // Adjacent word-like tokens (identifiers, keywords, numeric literals) always merge.
    if is_word_like(prev) && is_word_like(next) {
        return true;
    }

    // Numeric literal + `.` only merges when followed by another numeric literal (float);
    // `42.Equals(...)` does NOT merge because `.` is followed by an identifier.
    if prev.kind == SyntaxKind::Dot && next.kind == SyntaxKind::NumericLiteral {
        return true;
    }
    if prev.kind == SyntaxKind::NumericLiteral
        && next.kind == SyntaxKind::Dot
        && cst
            .tokens
            .get(j + 1)
            .is_some_and(|t| t.token.kind == SyntaxKind::NumericLiteral)
    {
        return true;
    }

    // Allow nested generic `>>` (split by parser from `>>` / `>>>` tokens).
    if prev.text == ">"
        && next.text == ">"
        && matches!(
            cst.nodes[cst.tokens[i].parent].kind,
            SyntaxKind::TypeArgumentList | SyntaxKind::TypeParameterList
        )
        && matches!(
            cst.nodes[cst.tokens[j].parent].kind,
            SyntaxKind::TypeArgumentList | SyntaxKind::TypeParameterList
        )
    {
        return false;
    }

    // Null-conditional access `x ? . y` / `x ? [0]`: Roslyn has no `?.` / `?[` token, so joining
    // the `?` to its `.` or `[` keeps the same tree (csfmt's lexer then reads one `?.` / `?[`).
    if prev.text == "?"
        && matches!(
            cst.nodes[cst.tokens[i].parent].kind,
            SyntaxKind::MemberAccessExpression | SyntaxKind::ElementAccessExpression
        )
        && matches!(next.kind, SyntaxKind::Dot | SyntaxKind::OpenBracket)
    {
        return false;
    }

    // Allow nullable array type `object?[]` and `new object?[n]` (parser splits `?[` into `?` + `[`).
    if prev.text == "?"
        && cst.nodes[cst.tokens[i].parent].kind == SyntaxKind::NullableType
        && next.kind == SyntaxKind::OpenBracket
    {
        return false;
    }

    // Check operator/punctuation pairs that form multi-character tokens or comments.
    let a = prev.text.as_bytes();
    let b = next.text.as_bytes();
    let (Some(&last_a), Some(&first_b)) = (a.last(), b.first()) else {
        return false;
    };

    // `/` followed by `/` or `*` would start a comment!
    if last_a == b'/' && (first_b == b'/' || first_b == b'*') {
        return true;
    }

    // Operators that combine with the next token into a longer operator: the lexer reads
    // the longest operator, so `--` + `-` stays `--` `-` (`a---b`) but `-` + `--` does not.
    if prev.kind == SyntaxKind::Operator
        || next.kind == SyntaxKind::Operator
        || prev.kind == SyntaxKind::Colon
        || prev.kind == SyntaxKind::Dot
    {
        // Operators are at most 4 bytes long: the first 4 bytes of the joined text decide.
        let mut joined = [0u8; 4];
        let bytes = prev.text.bytes().chain(next.text.bytes()).take(4);
        let mut len = 0;
        for (slot, b) in joined.iter_mut().zip(bytes) {
            *slot = b;
            len += 1;
        }
        return longest_operator_prefix(&joined[..len]) > prev.text.len();
    }

    false
}

/// The length of the longest operator or punctuation token (as csfmt's lexer reads it) that
/// `text` starts with.
fn longest_operator_prefix(text: &[u8]) -> usize {
    const OPERATORS: [&str; 30] = [
        ">>>=", "<<=", ">>=", ">>>", "??=", "==", "=>", "!=", "<=", ">=", "<<", ">>", "&&", "||",
        "&=", "|=", "^=", "+=", "-=", "*=", "/=", "%=", "++", "--", "->", "??", "?.", "?[", "::",
        "..",
    ];
    OPERATORS
        .iter()
        .filter(|op| text.starts_with(op.as_bytes()))
        .map(|op| op.len())
        .max()
        .unwrap_or(1)
}

fn is_word_like(tok: &SyntaxToken) -> bool {
    matches!(
        tok.kind,
        SyntaxKind::Identifier
            | SyntaxKind::Keyword
            | SyntaxKind::ContextualKeyword
            | SyntaxKind::NumericLiteral
    )
}
