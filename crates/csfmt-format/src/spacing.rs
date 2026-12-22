//! Pass 3: Horizontal token spacing rules over the CST (`csharp_space_*`).

use csfmt_config::{BinaryOperatorSpacing, DeclarationStatementSpacing, FormatOptions};
use csfmt_syntax::{SyntaxError, SyntaxKind, SyntaxToken, TextRange};

use crate::TextEdit;
use crate::cst::{CstIndex, FrozenInitializers, apply_edits, overlaps_any_error};
use crate::patterns::{PatternRole, PatternRoles};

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
        if !cst.is_in_error_node(i) && !frozen_before_comment {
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
            continue;
        }
        if cst.is_in_error_node(i) || cst.is_in_error_node(j) {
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
    if next.kind == SyntaxKind::OpenParen
        && next_pk == SyntaxKind::ParameterList
        && is_method_like_decl(cst.parent_kind(next_parent))
    {
        return bool_space(options.space_between_method_declaration_name_and_open_parenthesis);
    }
    if prev.kind == SyntaxKind::OpenParen
        && next.kind == SyntaxKind::CloseParen
        && prev_parent == next_parent
        && prev_pk == SyntaxKind::ParameterList
        && is_method_like_decl(cst.parent_kind(prev_parent))
    {
        return bool_space(
            options.space_between_method_declaration_empty_parameter_list_parentheses,
        );
    }
    if (prev.kind == SyntaxKind::OpenParen
        && prev_pk == SyntaxKind::ParameterList
        && is_method_like_decl(cst.parent_kind(prev_parent)))
        || (next.kind == SyntaxKind::CloseParen
            && next_pk == SyntaxKind::ParameterList
            && is_method_like_decl(cst.parent_kind(next_parent)))
    {
        return bool_space(options.space_between_method_declaration_parameter_list_parentheses);
    }

    // -------------------------------------------------------------------------
    // 4. Method call argument list `(` ... `)`
    // -------------------------------------------------------------------------
    if next.kind == SyntaxKind::OpenParen
        && next_pk == SyntaxKind::ArgumentList
        && is_method_call_like(cst.parent_kind(next_parent))
        && !prev.is_keyword("new")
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

    // -------------------------------------------------------------------------
    // 5. Parentheses in expressions, control-flow conditions, and other forms
    // -------------------------------------------------------------------------
    if (prev.kind == SyntaxKind::OpenParen && prev_pk == SyntaxKind::ParenthesizedExpression)
        || (next.kind == SyntaxKind::CloseParen && next_pk == SyntaxKind::ParenthesizedExpression)
    {
        if prev.kind == SyntaxKind::OpenParen && next.kind == SyntaxKind::CloseParen {
            return SpaceAction::None;
        }
        return bool_space(options.space_between_parentheses.expressions);
    }
    // `for (;;)`: Roslyn keeps a space after the second header semicolon before `)` only
    // when all three sections are empty (`for (; ; )`); `for (int i = 0; ;)` and
    // `for (var i = 0; i < n;)` get none.
    if prev.kind == SyntaxKind::Semicolon
        && prev_pk == SyntaxKind::ForStatement
        && next.kind == SyntaxKind::CloseParen
        && next_pk == SyntaxKind::ForStatement
        && i > 1
        && cst.tokens[i - 1].token.kind == SyntaxKind::Semicolon
        && cst.tokens[i - 2].token.kind == SyntaxKind::OpenParen
    {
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
    // `typeof(`, `nameof(`, `sizeof(`, `default(`, `checked(`, `unchecked(`, `new(`, `[Attr(`
    // Note: `new (T1, T2)[]` has `next_pk == TupleType`, which keeps a space after `new`,
    // whereas `new(...)` (`ArgumentList`) and `where T : new()` (`TypeParameterConstraintClause`) do not.
    if next.kind == SyntaxKind::OpenParen
        && (matches!(
            prev.text.as_str(),
            "typeof" | "nameof" | "sizeof" | "default" | "checked" | "unchecked"
        ) || (prev.is_keyword("new") && next_pk != SyntaxKind::TupleType)
            || (next_pk == SyntaxKind::ArgumentList
                && cst.parent_kind(next_parent) == Some(SyntaxKind::Attribute)))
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
    if prev.kind == SyntaxKind::OpenParen || next.kind == SyntaxKind::CloseParen {
        return SpaceAction::None;
    }

    // -------------------------------------------------------------------------
    // 6. Square brackets `[` and `]`
    // -------------------------------------------------------------------------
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
    // Implicitly typed multidimensional array `new[, ,]`: Roslyn separates consecutive
    // commas with a space (but `int[,,]` and `new int[,,]` stay compact).
    if prev_pk == SyntaxKind::ArrayCreationExpression
        && prev.kind == SyntaxKind::Comma
        && next.kind == SyntaxKind::Comma
    {
        let mut k = i;
        while k > 0 && cst.tokens[k].token.kind == SyntaxKind::Comma {
            k -= 1;
        }
        if cst.tokens[k].token.kind == SyntaxKind::OpenBracket
            && k > 0
            && cst.tokens[k - 1].token.is_keyword("new")
        {
            return SpaceAction::Single;
        }
    }
    // Multidimensional array rank `int[,]`: no spaces around commas inside rank brackets
    if matches!(
        prev_pk,
        SyntaxKind::ArrayType | SyntaxKind::ArrayCreationExpression
    ) && ((matches!(prev.kind, SyntaxKind::OpenBracket | SyntaxKind::Comma)
        && next.kind == SyntaxKind::Comma)
        || (prev.kind == SyntaxKind::Comma && next.kind == SyntaxKind::CloseBracket))
    {
        return SpaceAction::None;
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
    if prev.kind == SyntaxKind::Dot {
        return bool_space(options.space_after_dot);
    }
    if next.kind == SyntaxKind::Dot {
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
        return bool_space(options.space_before_comma);
    }
    if prev.kind == SyntaxKind::Comma {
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
    // 13. `csharp_space_around_declaration_statements = Ignore`
    // -------------------------------------------------------------------------
    if options.space_around_declaration_statements == DeclarationStatementSpacing::Ignore
        && existing.len() > 1
        && is_in_declaration_or_assignment(cst, prev_parent, next_parent)
    {
        return SpaceAction::Preserve;
    }

    // -------------------------------------------------------------------------
    // 14. Binary & assignment operators (`csharp_space_around_binary_operators`)
    // -------------------------------------------------------------------------
    if is_binary_or_assignment_operator_token(cst, i)
        || is_binary_or_assignment_operator_token(cst, j)
    {
        return match options.space_around_binary_operators {
            BinaryOperatorSpacing::BeforeAndAfter => SpaceAction::Single,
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

fn is_method_call_like(parent_kind: Option<SyntaxKind>) -> bool {
    matches!(
        parent_kind,
        Some(
            SyntaxKind::InvocationExpression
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
    if tok.kind != SyntaxKind::Operator {
        return false;
    }
    let pk = cst.nodes[cst.tokens[tok_idx].parent].kind;
    match pk {
        SyntaxKind::BinaryExpression => {
            // Exclude `..` (range) and relational patterns inside `is > 0`
            tok.text != ".." && is_direct_infix_operator(cst, tok_idx)
        }
        SyntaxKind::AssignmentExpression => true,
        SyntaxKind::FieldDeclaration
        | SyntaxKind::LocalDeclarationStatement
        | SyntaxKind::PropertyDeclaration
        | SyntaxKind::Parameter
        | SyntaxKind::EnumMemberDeclaration => tok.text == "=",
        _ => false,
    }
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

fn is_in_declaration_or_assignment(
    cst: &CstIndex<'_>,
    prev_parent: usize,
    next_parent: usize,
) -> bool {
    let is_decl_kind = |k: SyntaxKind| {
        matches!(
            k,
            SyntaxKind::LocalDeclarationStatement
                | SyntaxKind::FieldDeclaration
                | SyntaxKind::PropertyDeclaration
                | SyntaxKind::EnumMemberDeclaration
                | SyntaxKind::AssignmentExpression
        )
    };
    is_decl_kind(cst.nodes[prev_parent].kind)
        || is_decl_kind(cst.nodes[next_parent].kind)
        || cst.parent_kind(prev_parent).is_some_and(is_decl_kind)
        || cst.parent_kind(next_parent).is_some_and(is_decl_kind)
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

    // Operators that combine with the next byte into a longer operator.
    if prev.kind == SyntaxKind::Operator
        || next.kind == SyntaxKind::Operator
        || prev.kind == SyntaxKind::Colon
        || prev.kind == SyntaxKind::Dot
    {
        return matches!(
            (last_a, first_b),
            (b'=', b'=' | b'>')
                | (b'!', b'=')
                | (b'<', b'=' | b'<')
                | (b'>', b'=' | b'>')
                | (b'&', b'&' | b'=')
                | (b'|', b'|' | b'=')
                | (b'+', b'+' | b'=')
                | (b'-', b'-' | b'=' | b'>')
                | (b'*' | b'/' | b'%' | b'^', b'=')
                | (b'?', b'?' | b'.' | b'[')
                | (b':', b':')
                | (b'.', b'.')
        );
    }

    false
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
