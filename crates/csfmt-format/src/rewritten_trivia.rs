//! What Roslyn does to the trivia between two tokens when it rewrites it.
//!
//! The formatter regenerates the whole trivia span between two tokens (the previous token's
//! trailing trivia included) as soon as anything in it changes. Two side effects of that
//! are visible in `dotnet format` output and reproduced here:
//!
//! - a preprocessor directive in a rewritten span is formatted: its trailing whitespace is
//!   removed (not the text of a `#region`, `#endregion`, `#error` or `#warning` message)
//!   and its tokens are spaced like code ([`normalize_directive`]);
//! - when `end_of_line` is not configured, the span's line breaks are written with Roslyn's
//!   `NewLine` option, the platform newline, so a CRLF file formatted on macOS/Linux gets LF
//!   exactly where it was reformatted (see
//!   [`FormatOptions::rewritten_whitespace_newline`]).
//!
//! Structured trivia keeps its own line breaks: a directive's, a documentation comment's
//! (every `///` line) and disabled text; those inside a `/* */` comment are rewritten. Observed with SDK 10.0.401, which also always
//! rewrites a span that holds a documentation comment directly followed by a directive.

use csfmt_config::{BinaryOperatorSpacing, FormatOptions, IndentStyle};
use csfmt_syntax::{SyntaxKind, SyntaxToken, SyntaxTrivia};

use crate::indentation_tree::{OriginalLayout, TokenColumns};

/// Applies Roslyn's span rewriting to `after` (the output of the whitespace passes and file
/// hygiene, whose parse is `after_parse`) for every trivia span that differs from `original`
/// (their input). `newline` replaces the line breaks of those spans when given. Returns
/// `after` unchanged when the token streams do not line up.
pub(crate) fn apply(
    original: &OriginalLayout<'_>,
    after: &str,
    after_parse: &csfmt_syntax::Parse,
    newline: Option<&str>,
    options: &FormatOptions,
) -> String {
    let (before, before_parse) = (original.source(), original.parse());
    let before_tokens: Vec<&SyntaxToken> = before_parse.syntax().tokens().collect();
    let after_tokens: Vec<&SyntaxToken> = after_parse.syntax().tokens().collect();
    if before_tokens.len() != after_tokens.len()
        || before_tokens
            .iter()
            .zip(&after_tokens)
            .any(|(a, b)| a.kind != b.kind)
    {
        return after.to_string();
    }

    let cst = crate::cst::CstIndex::build(after_parse.syntax());
    let frozen = crate::cst::FrozenInitializers::build(&cst);
    let parameters =
        crate::cst::SuppressedParameters::build(&cst, options.preprocessor_symbols.is_some());
    let declarations = crate::spacing::suppressed_declaration_gaps(&cst, options, false);
    let columns = OutputColumns {
        cst: &cst,
        text: after,
        tab_width: options.tab_width,
    };
    // `#pragma warning disable format` regions (`IsSpacingSuppressed`): never rewritten.
    let suppressed = if after.contains("pragma") {
        crate::suppression::suppressed_ranges(after_parse.syntax())
    } else {
        Vec::new()
    };
    let mut out = String::with_capacity(after.len());
    let mut cursor = 0;
    // Start offsets in `before` of its bad directives.
    let bad = &before_parse.branch_directives().bad;
    for i in 0..after_tokens.len() {
        let gap = |tokens: &[&'_ SyntaxToken]| -> Vec<SyntaxTrivia> {
            let mut trivia = Vec::new();
            if i > 0 {
                trivia.extend(tokens[i - 1].trailing_trivia.iter().cloned());
            }
            trivia.extend(tokens[i].leading_trivia.iter().cloned());
            trivia
        };
        let new_gap = gap(&after_tokens);
        if new_gap.is_empty() {
            continue;
        }
        let at_eof = i + 1 == after_tokens.len();
        let (gap_start, gap_end) = (new_gap[0].range.start, new_gap[new_gap.len() - 1].range.end);
        if suppressed.iter().any(|&(start, end)| start <= gap_end && gap_start <= end) {
            continue;
        }
        let old_gap = gap(&before_tokens);
        // (Bad directives are no regions for `OnRegion`: an `#endregion` that closes none.)
        let has_region = old_gap.iter().any(|t| {
            t.kind == SyntaxKind::PreprocessorDirective
                && matches!(directive_keyword(&t.text), Some("region" | "endregion"))
        });
        // `ComplexTrivia.ShouldFormat`: no shape check (nor `OnRegion`) in a span whose spacing
        // is suppressed (edge-exclusive): inside a multi-line initializer or a parameter with
        // multi-line attributes (`AddSuppressAllOperationIfOnMultipleLine`: from the gap
        // after the token before `{`, or after `[`, to the gap before the closing delimiter
        // or the parameter's last token), or a declaration under
        // `csharp_space_around_declaration_statements = ignore`
        // (`SuppressVariableDeclaration`).
        let spacing_suppressed = (frozen.freezes_gap_before(i)
            && !frozen.is_collection_expression_open(&cst, i))
            || parameters.suppresses_gap_before(i)
            || declarations.get(i) == Some(&true);
        let rewritten = comparable(&old_gap, at_eof) != comparable(&new_gap, at_eof)
            || (at_eof && ends_with_unterminated_line(&old_gap))
            || (!spacing_suppressed
                && (has_doc_comment_followed_by_directive(&new_gap)
                    || (options.indent_style == IndentStyle::Tab
                        && is_complex_before_line_start(&old_gap))
                    || continues_trailing_comment(&new_gap, after, after_tokens[i], options.tab_width)
                    || lone_cr_mismeasures_indentation(
                        &old_gap,
                        visual_column(after, after_tokens[i].range.start, options.tab_width),
                        options.tab_width,
                    )
                    || (comment_before_continuation(&cst, i, &new_gap, after, options.tab_width)
                        && !original.keeps_comments(i, cst.tokens.len(), &columns))
                    || (has_region
                        && region_off_base_indentation(&old_gap, i == 0, options.tab_width, |offset| {
                            if bad.binary_search(&offset).is_ok() {
                                return None;
                            }
                            original
                                .base_indentation_at_offset(offset, cst.tokens.len(), &columns)
                                .or(at_eof.then_some(0))
                        }))));
        if !rewritten {
            continue;
        }
        let start = new_gap[0].range.start;
        out.push_str(&after[cursor..start]);
        // Roslyn measures from the original text (`TreeData.GetOriginalColumn`).
        let span_start = if i == 0 {
            0
        } else {
            let token = before_tokens[i - 1];
            column(before, token.range.start, options.tab_width) + token.text.chars().count()
        };
        let mut old_directives = old_gap
            .iter()
            .filter(|t| t.kind == SyntaxKind::PreprocessorDirective)
            .map(|t| (t.range.start, column(before, t.range.start, options.tab_width)));
        let mut old_comments = old_gap
            .iter()
            .filter(|t| t.kind == SyntaxKind::MultiLineComment)
            .map(|t| column(before, t.range.start, options.tab_width));
        let mut owned_line_break = false;
        for trivia in &new_gap {
            // `TryFormatMultiLineCommentTrivia` rewrites the text of a block comment that
            // moves (to reindent its lines), not of one that stays at its column.
            let moved_comment = trivia.kind == SyntaxKind::MultiLineComment
                && old_comments.next()
                    != Some(column(after, trivia.range.start, options.tab_width));
            match trivia.kind {
                SyntaxKind::EndOfLine if !owned_line_break => {
                    out.push_str(newline.unwrap_or(&trivia.text));
                }
                // The text of a block comment that moves is rewritten too.
                SyntaxKind::MultiLineComment if newline.is_some() && moved_comment => {
                    push_with_line_breaks(&mut out, &trivia.text, newline.unwrap_or("\n"));
                }
                SyntaxKind::PreprocessorDirective => {
                    let (old_start, directive) = old_directives.next().unwrap_or((0, 0));
                    let columns = DirectiveColumns {
                        span_start,
                        directive,
                        bad_elif: directive_keyword(&trivia.text) == Some("elif")
                            && bad.binary_search(&old_start).is_ok(),
                    };
                    out.push_str(&normalize_directive(&trivia.text, options, columns));
                }
                _ => out.push_str(&trivia.text),
            }
            owned_line_break = matches!(
                trivia.kind,
                SyntaxKind::PreprocessorDirective | SyntaxKind::XmlDocComment
            );
        }
        cursor = new_gap[new_gap.len() - 1].range.end;
    }
    out.push_str(&after[cursor..]);
    out
}

/// `CodeShapeAnalyzer.OnRegion`: Roslyn reformats the trivia when a `#region` or
/// `#endregion` starting its line is not at `GetBaseIndentation` of its position (`base`,
/// by byte offset in the original document; `None` for a bad directive). That rewrites the span even when the region
/// keeps its column (in disabled code, `LineColumnRule.Preserve`), so the other directives
/// of the span are formatted.
fn region_off_base_indentation(
    gap: &[SyntaxTrivia],
    at_file_start: bool,
    tab_width: usize,
    base: impl Fn(usize) -> Option<usize>,
) -> bool {
    let mut line_start = at_file_start;
    let mut indentation = 0;
    for t in gap {
        match t.kind {
            SyntaxKind::Whitespace => {
                if line_start {
                    indentation += width(&t.text, tab_width);
                }
            }
            SyntaxKind::EndOfLine => {
                line_start = true;
                indentation = 0;
            }
            SyntaxKind::DisabledText if t.text.ends_with(['\n', '\r']) => {
                line_start = true;
                indentation = 0;
            }
            SyntaxKind::PreprocessorDirective
                if line_start
                    && matches!(directive_keyword(&t.text), Some("region" | "endregion"))
                    && base(t.range.start).is_some_and(|b| b != indentation) =>
            {
                return true;
            }
            _ => line_start = false,
        }
    }
    false
}

/// Roslyn measures the indentation of the token after complex trivia (with a comment, a
/// directive or disabled text) on the text after the span's last `\n` (`ComplexTrivia`:
/// `GetLastLineText`). After a lone `\r` line break that text also holds the line before it,
/// so the token's indentation operation finds the wrong width and rewrites the span (its
/// line breaks then get the platform newline).
fn lone_cr_mismeasures_indentation(gap: &[SyntaxTrivia], column: usize, tab_width: usize) -> bool {
    if gap
        .iter()
        .all(|t| matches!(t.kind, SyntaxKind::Whitespace | SyntaxKind::EndOfLine))
    {
        return false;
    }
    let text: String = gap.iter().map(|t| t.text.as_str()).collect();
    let tail = text.rfind('\n').map_or(text.as_str(), |i| &text[i + 1..]);
    tail.contains('\r') && width(tail, tab_width) != column
}

/// The display width of `text` from column 0 (every character but a tab is one column).
fn width(text: &str, tab_width: usize) -> usize {
    let tab_width = tab_width.max(1);
    text.chars()
        .fold(0, |col, c| if c == '\t' { col + tab_width - col % tab_width } else { col + 1 })
}

/// The column of `offset` in `text`, lines ending at `\n` or `\r`.
fn visual_column(text: &str, offset: usize, tab_width: usize) -> usize {
    let line_start = text[..offset].rfind(['\n', '\r']).map_or(0, |i| i + 1);
    width(&text[line_start..offset], tab_width)
}

fn push_with_line_breaks(out: &mut String, text: &str, newline: &str) {
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str(newline);
            }
            '\n' => out.push_str(newline),
            c => out.push(c),
        }
    }
}

/// The span's text as far as Roslyn's decision to rewrite it goes: line break kinds are
/// not compared (`end_of_line` is applied separately) and neither is the final newline.
fn comparable(gap: &[SyntaxTrivia], at_eof: bool) -> String {
    let text: String = gap.iter().map(|t| t.text.as_str()).collect();
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    if at_eof {
        text.trim_end_matches('\n').to_string()
    } else {
        text
    }
}

/// Where a directive of a rewritten span stands, for the widths Roslyn gives the whitespace
/// it rewrites (see [`normalize_directive`]).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DirectiveColumns {
    /// The original column after the token before the span (`AbstractTriviaFormatter`'s
    /// initial column, which `CSharpStructuredTriviaFormatEngine` gets), 0 at the start of
    /// the file.
    pub(crate) span_start: usize,
    /// The original column of the directive's `#`.
    pub(crate) directive: usize,
    /// An `#elif` that does not belong to the innermost open directive (a bad directive):
    /// Roslyn's parser keeps the text after its keyword as disabled text.
    pub(crate) bad_elif: bool,
}

/// Whether the directive `line` can change in a rewritten span: it is not normalized, or it
/// is an `#elif` and `rewrites_elif` (see [`rewrites_elif`]).
pub(crate) fn may_rewrite_directive(line: &str, rewrites_elif: bool, options: &FormatOptions) -> bool {
    normalize_directive(line, options, DirectiveColumns::default()) != line
        || (rewrites_elif && directive_keyword(line) == Some("elif"))
}

/// Whether a normalized `#elif` is a reason to run [`apply`]: when the original document has a
/// bad one, whose text is rewritten. Also when `after` has line breaks other than `\n` that
/// [`apply`] would write as `newline`.
pub(crate) fn rewrites_elif(
    original: &OriginalLayout<'_>,
    after: &str,
    newline: Option<&str>,
    options: &FormatOptions,
) -> bool {
    options.preprocessor_symbols.is_some()
        && (original
            .parse()
            .branch_directives()
            .bad
            .iter()
            .any(|&start| directive_keyword(&original.source()[start..]) == Some("elif"))
            || (newline.is_some() && after.contains(['\r', '\u{85}', '\u{2028}', '\u{2029}'])))
}

/// The keyword of a directive (`elif` for `#  elif X`).
fn directive_keyword(text: &str) -> Option<&str> {
    let body = text.strip_prefix('#')?.trim_start_matches([' ', '\t']);
    let end = body.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(body.len());
    (end > 0).then(|| &body[..end])
}

/// A directive as Roslyn's `CSharpStructuredTriviaFormatEngine` formats it in a rewritten
/// span (verified with `dotnet format whitespace`): no space between `#` and the keyword
/// (`StructuredTriviaFormattingRule`) nor before the end of the directive, one space between
/// words, after a comma and around the `-` of `#line`, none after `(`, before `)` or a comma
/// (`#line (1, 1) - (1, 100) 5 "a.razor"`, `#pragma warning disable CS1, CS2`). The
/// expression of `#if` and `#elif` follows the user's options like code
/// (`SpacingFormattingRule`): `csharp_space_after_keywords_in_control_flow_statements`
/// between `#if` and `(`, `csharp_space_between_parentheses = expressions` inside
/// parentheses and `csharp_space_around_binary_operators` around `&&`, `||`, `==`, `!=`
/// (`ignore` keeps the original width, as spaces); nothing after `!`. The comma options do
/// not apply (the commas are not in an argument list).
///
/// The message of `#region`, `#endregion`, `#error` and `#warning` is kept as it is. A `//`
/// comment at the end (also right after one of those keywords) keeps its text and the
/// whitespace before it, unless that whitespace holds a tab (`ShouldFormatSingleLine`):
/// then Roslyn writes it as spaces up to the next tab stop counted from
/// `columns.span_start` plus the formatted directive's width, and appends to the comment as
/// many spaces as the original whitespace and comment were wide (observed:
/// `#if A\t// c` after `int x = 1;` at column 8 becomes `#if A    // c       `).
/// After `#`, an unknown word is a bad directive: one space, the rest kept. The text after
/// a bad `#elif` is disabled text, which the trivia formatter always rewrites like such a
/// comment, tab or not (observed: `#elif X` becomes `#elif X  `).
pub(crate) fn normalize_directive<'a>(
    text: &'a str,
    options: &FormatOptions,
    columns: DirectiveColumns,
) -> std::borrow::Cow<'a, str> {
    use std::borrow::Cow;
    let trimmed = || Cow::Borrowed(text.trim_end_matches([' ', '\t']));
    let Some(body) = text.strip_prefix('#') else {
        return trimmed();
    };
    // A shebang: `CSharpStructuredTriviaFormatEngine` puts a space after the `#`
    // (observed with SDK 10.0.401), the rest is its message.
    if let Some(message) = body.strip_prefix('!') {
        return Cow::Owned(format!("# !{message}"));
    }
    let body_start = body.trim_start_matches([' ', '\t']);
    let keyword_len = body_start
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(body_start.len());
    let (keyword, rest) = body_start.split_at(keyword_len);
    if keyword.is_empty() {
        return trimmed();
    }
    let rest_offset = text.len() - rest.len();
    let after_keyword = rest.trim_start_matches([' ', '\t']);
    let comment_after_keyword = after_keyword.starts_with("//");
    let (head, tail) = match keyword {
        "elif" if columns.bad_elif => {
            (format!("#{keyword}"), (!after_keyword.trim_end().is_empty()).then_some(rest_offset))
        }
        "region" | "endregion" | "error" | "warning" if comment_after_keyword => {
            (format!("#{keyword}"), Some(rest_offset))
        }
        "region" | "endregion" | "error" | "warning" => {
            if after_keyword.trim_end().is_empty() {
                (format!("#{keyword}"), None)
            } else {
                // A message: kept, trailing whitespace included.
                let normalized = format!("#{keyword}{rest}");
                return if normalized == text { Cow::Borrowed(text) } else { Cow::Owned(normalized) };
            }
        }
        // Anything after `#else` or `#endif` but a comment is skipped text: left alone.
        "else" | "endif" if !after_keyword.is_empty() && !comment_after_keyword => {
            return trimmed();
        }
        "define" | "undef" | "if" | "elif" | "else" | "endif" | "nullable" | "pragma"
        | "line" => {
            let Some((args, comment)) =
                normalize_directive_arguments(keyword, rest, text, rest_offset, options, columns)
            else {
                return trimmed();
            };
            (format!("#{keyword}{args}"), comment)
        }
        _ if rest.starts_with(|c: char| c.is_alphanumeric() || c == '_') => return trimmed(),
        _ if comment_after_keyword => (format!("# {keyword}"), Some(rest_offset)),
        _ if rest.trim().is_empty() => (format!("# {keyword}"), None),
        _ => (format!("# {keyword}{rest}"), None),
    };
    let mut normalized = head;
    if let Some(start) = tail {
        // `text[start..]`: the whitespace before the comment, then the comment.
        let tail = &text[start..];
        let ws_len = tail.len() - tail.trim_start_matches([' ', '\t']).len();
        let (ws, comment) = tail.split_at(ws_len);
        if ws.contains('\t') || columns.bad_elif {
            let tab_width = options.tab_width.max(1);
            let at = columns.span_start + normalized.chars().count();
            let spaces = if ws.contains('\t') { advance(at, ws, tab_width) - at } else { ws.len() };
            let original_end = advance(columns.directive, &text[..start], tab_width);
            let trail = advance(original_end, tail, tab_width) - original_end;
            normalized.push_str(&" ".repeat(spaces));
            normalized.push_str(comment);
            normalized.push_str(&" ".repeat(trail));
        } else {
            normalized.push_str(tail);
        }
    }
    if normalized == text { Cow::Borrowed(text) } else { Cow::Owned(normalized) }
}

/// The column after `text` written from column `col` (tabs to the next tab stop).
fn advance(col: usize, text: &str, tab_width: usize) -> usize {
    text.chars()
        .fold(col, |col, c| if c == '\t' { col + tab_width - col % tab_width } else { col + 1 })
}

/// The tokens after a directive keyword, spaced like Roslyn (see [`normalize_directive`]),
/// with a leading space when there is any, and the offset in `text` (the whole directive,
/// where `rest` starts at `rest_offset`) of the whitespace before a trailing comment; `None`
/// for text it does not recognize.
fn normalize_directive_arguments(
    keyword: &str,
    rest: &str,
    text: &str,
    rest_offset: usize,
    options: &FormatOptions,
    columns: DirectiveColumns,
) -> Option<(String, Option<usize>)> {
    // (token, offset of the whitespace before it, in `rest`)
    let mut tokens: Vec<(&str, usize)> = Vec::new();
    let mut comment: Option<usize> = None;
    let mut i = 0;
    let mut ws_start = 0;
    let bytes = rest.as_bytes();
    while i < rest.len() {
        let c = bytes[i];
        let start = i;
        match c {
            b' ' | b'\t' => {
                i += 1;
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                comment = Some(rest_offset + ws_start);
                break;
            }
            b'"' => {
                i += 1 + rest[i + 1..].find('"')? + 1;
            }
            b'&' | b'|' | b'=' if bytes.get(i + 1) == Some(&c) => i += 2,
            b'!' if bytes.get(i + 1) == Some(&b'=') => i += 2,
            b'!' | b'(' | b')' | b',' | b'-' => i += 1,
            _ if c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80 => {
                while i < rest.len()
                    && (bytes[i].is_ascii_alphanumeric()
                        || matches!(bytes[i], b'_' | b'.')
                        || bytes[i] >= 0x80)
                {
                    i += 1;
                }
            }
            _ => return None,
        }
        tokens.push((&rest[start..i], ws_start));
        ws_start = i;
    }
    let expression = matches!(keyword, "if" | "elif");
    let tab_width = options.tab_width.max(1);
    let binary = |t: &str| matches!(t, "&&" | "||" | "==" | "!=");
    let mut out = String::with_capacity(rest.len());
    let mut previous: Option<&str> = None;
    for (token, ws_start) in tokens {
        let spaces = match previous {
            // `#if (`: like `if (`; `#elif (` gets the default space.
            None if expression && token == "(" && keyword == "if" => {
                usize::from(options.space_after_keywords_in_control_flow_statements)
            }
            None => 1,
            Some(prev) if expression && (prev == "(" || token == ")") => {
                usize::from(options.space_between_parentheses.expressions)
            }
            Some("!") => 0,
            Some(prev) if expression && (binary(prev) || binary(token)) => {
                match options.space_around_binary_operators {
                    BinaryOperatorSpacing::BeforeAndAfter => 1,
                    BinaryOperatorSpacing::None => 0,
                    // `PreserveSpaces`: the original width, measured in the original line.
                    BinaryOperatorSpacing::Ignore => {
                        let ws_end = ws_start + rest[ws_start..].len()
                            - rest[ws_start..].trim_start_matches([' ', '\t']).len();
                        let from = advance(
                            columns.directive,
                            &text[..rest_offset + ws_start],
                            tab_width,
                        );
                        advance(from, &rest[ws_start..ws_end], tab_width) - from
                    }
                }
            }
            // One space everywhere else (between words, after a comma) but before a comma
            // or `)` and after `(`.
            Some(prev) => usize::from(!(token == "," || token == ")" || prev == "(")),
        };
        out.extend(std::iter::repeat_n(' ', spaces));
        out.push_str(token);
        previous = Some(token);
    }
    Some((out, comment))
}

fn column(text: &str, offset: usize, tab_width: usize) -> usize {
    let tab_width = tab_width.max(1);
    let line_start = text[..offset].rfind('\n').map_or(0, |i| i + 1);
    text[line_start..offset]
        .chars()
        .fold(0, |col, c| if c == '\t' { col + tab_width - col % tab_width } else { col + 1 })
}

/// A comment line before a token that continues its statement or member (not a closing
/// delimiter), away from the column where that construct starts: Roslyn always regenerates
/// such a span.
fn comment_before_continuation(
    cst: &crate::cst::CstIndex<'_>,
    tok_idx: usize,
    gap: &[SyntaxTrivia],
    text: &str,
    tab_width: usize,
) -> bool {
    let Some(entry) = cst.tokens.get(tok_idx) else {
        return false;
    };
    if matches!(
        entry.token.kind,
        SyntaxKind::CloseBrace | SyntaxKind::CloseParen | SyntaxKind::CloseBracket
    ) {
        return false;
    }
    let mut node = Some(entry.parent);
    let construct = loop {
        let Some(id) = node else {
            return false;
        };
        let n = &cst.nodes[id];
        if n.kind.is_statement() || n.kind.is_member_declaration() {
            if n.first_tok == tok_idx {
                return false;
            }
            break n;
        }
        node = n.parent;
    };
    let start = cst.tokens[construct.first_tok].token.range.start;
    let line_start = text[..start].rfind('\n').map_or(0, |i| i + 1);
    let indent_end = line_start
        + text[line_start..]
            .bytes()
            .take_while(|b| *b == b' ' || *b == b'\t')
            .count();
    let start_col = column(text, indent_end, tab_width);
    let mut at_line_start = false;
    for trivia in gap {
        match trivia.kind {
            SyntaxKind::EndOfLine => at_line_start = true,
            SyntaxKind::Whitespace => {}
            SyntaxKind::SingleLineComment | SyntaxKind::MultiLineComment
                if at_line_start && column(text, trivia.range.start, tab_width) != start_col =>
            {
                return true;
            }
            _ => at_line_start = false,
        }
    }
    false
}

/// A `//` comment line aligned with a trailing `//` comment right above it (and not with
/// the code that follows), which Roslyn always regenerates.
fn continues_trailing_comment(
    gap: &[SyntaxTrivia],
    text: &str,
    next_token: &SyntaxToken,
    tab_width: usize,
) -> bool {
    let column = |offset: usize| {
        let line_start = text[..offset].rfind('\n').map_or(0, |i| i + 1);
        text[line_start..offset]
            .chars()
            .fold(0, |col, c| if c == '\t' { col + tab_width - col % tab_width } else { col + 1 })
    };
    let Some(trailing) = gap
        .iter()
        .take_while(|t| t.kind != SyntaxKind::EndOfLine)
        .find(|t| t.kind == SyntaxKind::SingleLineComment)
    else {
        return false;
    };
    let trailing_col = column(trailing.range.start);
    if trailing_col == column(next_token.range.start) {
        return false;
    }
    let mut lines_after = 0;
    for trivia in gap {
        match trivia.kind {
            SyntaxKind::EndOfLine => lines_after += 1,
            SyntaxKind::SingleLineComment if lines_after == 1 => {
                return column(trivia.range.start) == trailing_col;
            }
            SyntaxKind::Whitespace => {}
            _ if lines_after >= 1 => return false,
            _ => {}
        }
    }
    false
}

/// A trivia span that ends a line before its token and holds a comment, a directive or
/// disabled text: with `indent_style = tab`, Roslyn's `ComplexTrivia.ShouldFormat` always
/// formats it (it skips `CodeShapeAnalyzer`).
fn is_complex_before_line_start(gap: &[SyntaxTrivia]) -> bool {
    gap.iter().any(|t| t.kind == SyntaxKind::EndOfLine)
        && gap.iter().any(|t| {
            matches!(
                t.kind,
                SyntaxKind::SingleLineComment
                    | SyntaxKind::MultiLineComment
                    | SyntaxKind::XmlDocComment
                    | SyntaxKind::PreprocessorDirective
                    | SyntaxKind::DisabledText
            )
        })
}

/// An indented documentation comment directly followed by a directive. Roslyn's
/// The span before the end of the file when the file does not end with a line break after
/// a line holding something (a directive, a comment, disabled text): `EndOfFileTokenFormattingRule`
/// preserves the lines before the end-of-file token, whose indentation is 0, and the span's
/// `Spaces` is the width of its last line (`ProcessTextBetweenTokens`), so
/// `ApplyPreserveLinesOperation` asks for `WithIndentation(0)`, which reformats the whole span
/// (`AbstractComplexTrivia.WithIndentation`) without asking `CodeShapeAnalyzer`. A file
/// whose code sits in an inactive `#if` is all such a span: every directive in it is
/// formatted (`#if (A||B)` becomes `#if (A || B)`). (A last line of whitespace only is
/// removed by the other passes, which rewrites the span anyway.)
fn ends_with_unterminated_line(gap: &[SyntaxTrivia]) -> bool {
    let text: String = gap.iter().map(|t| t.text.as_str()).collect();
    text.rfind(['\n', '\r'])
        .is_some_and(|last_break| last_break + 1 < text.len())
}

/// `CodeShapeAnalyzer` does not reset the line's indentation after a documentation comment
/// (its line breaks are inside the trivia), so a directive right below it looks indented and
/// the span is always reformatted. Not when the comment is at column 0, nor after a blank
/// line (its `EndOfLine` trivia resets the indentation, `OnEndOfLine`).
fn has_doc_comment_followed_by_directive(gap: &[SyntaxTrivia]) -> bool {
    (0..gap.len()).any(|i| {
        let first_of_comment = i == 0
            || !matches!(
                gap[..i]
                    .iter()
                    .rev()
                    .find(|t| !matches!(t.kind, SyntaxKind::Whitespace | SyntaxKind::EndOfLine))
                    .map(|t| t.kind),
                Some(SyntaxKind::XmlDocComment)
            );
        let indented = i > 1
            && gap[i - 1].kind == SyntaxKind::Whitespace
            && gap[i - 2].kind == SyntaxKind::EndOfLine;
        gap[i].kind == SyntaxKind::XmlDocComment
            && first_of_comment
            && indented
            && directive_below_doc_comment(&gap[i + 1..])
    })
}

/// Whether `rest`, the trivia after a documentation comment, reaches a directive before a
/// blank line (in csfmt's tree, the comment's last line break is an `EndOfLine` trivia of its
/// own; Roslyn's comment holds it, so only a second one is a blank line).
fn directive_below_doc_comment(rest: &[SyntaxTrivia]) -> bool {
    let mut line_breaks = 0;
    for t in rest {
        match t.kind {
            SyntaxKind::Whitespace => {}
            SyntaxKind::XmlDocComment => line_breaks = 0,
            SyntaxKind::EndOfLine => {
                line_breaks += 1;
                if line_breaks > 1 {
                    return false;
                }
            }
            kind => return kind == SyntaxKind::PreprocessorDirective,
        }
    }
    false
}

/// Token columns of the formatted output.
struct OutputColumns<'c, 'a> {
    cst: &'c crate::cst::CstIndex<'a>,
    text: &'c str,
    tab_width: usize,
}

impl TokenColumns for OutputColumns<'_, '_> {
    fn column(&self, tok: usize) -> usize {
        column(self.text, self.cst.tokens[tok].token.range.start, self.tab_width)
    }

    fn first_on_line(&self, mut tok: usize) -> usize {
        while tok > 0 && self.cst.tokens_on_same_line(tok - 1, tok) {
            tok -= 1;
        }
        tok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`super::apply`] on texts without their parses.
    fn apply(before: &str, after: &str, newline: Option<&str>, options: &FormatOptions) -> String {
        let before_parse = crate::parse_source(before, options);
        let after_parse = crate::parse_source(after, options);
        let original = OriginalLayout::new(before, options, &before_parse);
        super::apply(&original, after, &after_parse, newline, options)
    }

    #[test]
    fn only_rewritten_spans_get_the_new_line_breaks() {
        let before = "class C\r\n{\r\n    int a;\r\n\r\n      int b;\r\n\r\n    int c;\r\n}\r\n";
        let after = "class C\r\n{\r\n    int a;\r\n\r\n    int b;\r\n\r\n    int c;\r\n}\r\n";
        let options = FormatOptions::default();
        // Verified with `dotnet format whitespace` on macOS: the line break after `int a;`
        // and the blank line before the reindented `int b;` become LF.
        assert_eq!(
            apply(before, after, Some("\n"), &options),
            "class C\r\n{\r\n    int a;\n\n    int b;\r\n\r\n    int c;\r\n}\r\n"
        );
    }

    #[test]
    fn span_with_doc_comment_followed_by_directive_is_rewritten() {
        let text = "class C\r\n{\r\n    int a;\r\n\r\n    /// <summary>x</summary>\r\n    /// <remarks>y</remarks>\r\n#if DEBUG\r\n    [Obsolete]\r\n#endif\r\n    int b;\r\n}\r\n";
        let options = FormatOptions {
            preprocessor_symbols: Some(Vec::new()),
            ..FormatOptions::default()
        };
        assert_eq!(
            apply(text, text, Some("\n"), &options),
            "class C\r\n{\r\n    int a;\n\n    /// <summary>x</summary>\r\n    /// <remarks>y</remarks>\r\n#if DEBUG\r\n    [Obsolete]\r\n#endif\r\n    int b;\r\n}\r\n"
        );
    }

    #[test]
    fn directive_line_breaks_are_kept_in_rewritten_spans() {
        // Verified with `dotnet format whitespace` on macOS.
        let text = "class C\r\n{\r\n    int b => 1;\r\n#pragma warning restore X\r\n\r\n    /// <summary>x</summary>\r\n#pragma warning disable X\r\n    int c;\r\n}\r\n";
        let options = FormatOptions {
            preprocessor_symbols: Some(Vec::new()),
            ..FormatOptions::default()
        };
        assert_eq!(
            apply(text, text, Some("\n"), &options),
            "class C\r\n{\r\n    int b => 1;\n#pragma warning restore X\r\n\n    /// <summary>x</summary>\r\n#pragma warning disable X\r\n    int c;\r\n}\r\n"
        );
    }

    #[test]
    fn rewritten_spans_trim_directives_but_not_messages() {
        // Verified with `dotnet format whitespace`: only spans that change are rewritten.
        let before = "class C\n{\n    int a;   \n#pragma warning disable X   \n    int b;\n#pragma warning disable Y   \n    int c;\n    #region a   \n      int d;\n}\n";
        let after = "class C\n{\n    int a;\n#pragma warning disable X   \n    int b;\n#pragma warning disable Y   \n    int c;\n    #region a   \n    int d;\n}\n";
        assert_eq!(
            apply(before, after, None, &FormatOptions::default()),
            "class C\n{\n    int a;\n#pragma warning disable X\n    int b;\n#pragma warning disable Y   \n    int c;\n    #region a   \n    int d;\n}\n"
        );
    }

    #[test]
    fn directives_are_normalized_like_roslyns_structured_trivia_formatter() {
        // Verified with `dotnet format whitespace` (directives indented, so their spans are
        // rewritten).
        for (input, expected) in [
            ("#define   A", "#define A"),
            ("#  undef  B", "#undef B"),
            ("#nullable    restore   warnings", "#nullable restore warnings"),
            (
                "#pragma  warning   disable   CS1591 ,CS0168,  CS0219   // comment",
                "#pragma warning disable CS1591, CS0168, CS0219   // comment",
            ),
            ("#pragma warning disable  CS1 , CS2,", "#pragma warning disable CS1, CS2,"),
            (
                "#pragma   checksum  \"file.cs\"  \"{406EA660}\"  \"ab\"",
                "#pragma checksum \"file.cs\" \"{406EA660}\" \"ab\"",
            ),
            ("#if(A||B)&&!  C", "#if (A || B) && !C"),
            ("#elif  A==B  ||  (A!=true)", "#elif A == B || (A != true)"),
            ("#elif  !(A)//c", "#elif !(A)//c"),
            ("#else   // c", "#else   // c"),
            ("#if A  // c  ", "#if A  // c  "),
            ("#line (1,1)-(1,100) 5 \"a.razor\"", "#line (1, 1) - (1, 100) 5 \"a.razor\""),
            ("#line   200   \"x.cs\"", "#line 200 \"x.cs\""),
            ("#error   bad   thing  ", "#error   bad   thing  "),
            ("#  region   R  ", "#region   R  "),
            ("#  endregion  ", "#endregion"),
            ("#foo   bar  ", "# foo   bar  "),
        ] {
            assert_eq!(
                normalize_directive(input, &FormatOptions::default(), DirectiveColumns::default()),
                expected,
                "{input}"
            );
        }
    }

    #[test]
    fn with_tabs_every_span_with_comments_or_directives_before_a_line_start_is_rewritten() {
        // Verified with `dotnet format whitespace` on macOS (`indent_style = tab`):
        // `ComplexTrivia.ShouldFormat` formats such spans without asking `CodeShapeAnalyzer`,
        // so their line breaks become LF and their directives are formatted; spans of
        // whitespace only are left alone.
        let text = "#!/usr/bin/env dotnet  \r\nclass C\r\n{\r\n\tint x;\r\n#pragma warning disable X  \r\n\r\n\tint y;\r\n\t// c\r\n\tint z;\r\n}\r\n";
        let options = FormatOptions {
            indent_style: IndentStyle::Tab,
            preprocessor_symbols: Some(Vec::new()),
            ..FormatOptions::default()
        };
        assert_eq!(
            apply(text, text, Some("\n"), &options),
            "# !/usr/bin/env dotnet  \r\nclass C\r\n{\r\n\tint x;\n#pragma warning disable X\r\n\n\tint y;\n\t// c\n\tint z;\r\n}\r\n"
        );
        let spaces = FormatOptions {
            preprocessor_symbols: Some(Vec::new()),
            ..FormatOptions::default()
        };
        assert_eq!(apply(text, text, Some("\n"), &spaces), text);
    }

    #[test]
    fn spans_with_indented_doc_comments_followed_by_directives_are_formatted() {
        // Verified with `dotnet format whitespace`: every directive of such a span is
        // formatted, but not when the documentation comment is at column 0 (Polly).
        let text = "namespace N;\n\n#pragma warning disable A,B // x\n\n/// <summary>x</summary>\n#pragma  warning disable X,Y\npublic class C\n{\n    int a;\n#pragma warning disable A,B\n    /// <summary>x</summary>\n#pragma  warning disable X,Y\n#pragma  warning disable Z,W\n    int b;\n#pragma  warning disable A,B\n    int c;\n}\n";
        let expected = "namespace N;\n\n#pragma warning disable A,B // x\n\n/// <summary>x</summary>\n#pragma  warning disable X,Y\npublic class C\n{\n    int a;\n#pragma warning disable A, B\n    /// <summary>x</summary>\n#pragma warning disable X, Y\n#pragma warning disable Z, W\n    int b;\n#pragma  warning disable A,B\n    int c;\n}\n";
        let options = FormatOptions {
            preprocessor_symbols: Some(Vec::new()),
            ..FormatOptions::default()
        };
        assert_eq!(apply(text, text, None, &options), expected);
    }
}
