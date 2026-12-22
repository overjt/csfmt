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

use csfmt_config::{BinaryOperatorSpacing, FormatOptions};
use csfmt_syntax::{SyntaxKind, SyntaxToken, SyntaxTrivia};

use crate::indentation_tree::{OriginalLayout, TokenColumns};

/// Applies Roslyn's span rewriting to `after` (the output of the whitespace passes and file
/// hygiene) for every trivia span that differs from `before` (their input). `newline`
/// replaces the line breaks of those spans when given. Returns `after` unchanged when the
/// token streams do not line up.
pub(crate) fn apply(
    before: &str,
    after: &str,
    newline: Option<&str>,
    options: &FormatOptions,
) -> String {
    let before_parse = crate::parse_source(before, options);
    let after_parse = crate::parse_source(after, options);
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
    let original = OriginalLayout::new(before, options);
    let columns = OutputColumns {
        cst: &cst,
        text: after,
        tab_width: options.tab_width,
    };
    let frozen = crate::cst::FrozenInitializers::build(&cst);
    // (`#pragma warning disable format` regions are left alone.)
    let suppressed = if options.indent_style == csfmt_config::IndentStyle::Tab {
        crate::suppression::suppressed_ranges(after_parse.syntax())
    } else {
        Vec::new()
    };
    let mut out = String::with_capacity(after.len());
    let mut cursor = 0;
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
        let old_gap = gap(&before_tokens);
        let rewritten = comparable(&old_gap, at_eof) != comparable(&new_gap, at_eof)
            || has_doc_comment_followed_by_directive(&new_gap)
            || (formatted_with_tabs(&cst, &frozen, i, &new_gap, after, options)
                && !suppressed.iter().any(|&(start, end)| {
                    start <= new_gap[new_gap.len() - 1].range.end && new_gap[0].range.start < end
                }))
            || continues_trailing_comment(&new_gap, after, after_tokens[i], options.tab_width)
            || (comment_before_continuation(&cst, i, &new_gap, after, options.tab_width)
                && !original.keeps_comments(i, cst.tokens.len(), &columns));
        if !rewritten {
            continue;
        }
        let start = new_gap[0].range.start;
        out.push_str(&after[cursor..start]);
        let mut owned_line_break = false;
        for trivia in &new_gap {
            match trivia.kind {
                SyntaxKind::EndOfLine if !owned_line_break => {
                    out.push_str(newline.unwrap_or(&trivia.text));
                }
                // Block comment text is rewritten too.
                SyntaxKind::MultiLineComment if newline.is_some() => {
                    push_with_line_breaks(&mut out, &trivia.text, newline.unwrap_or("\n"));
                }
                SyntaxKind::PreprocessorDirective => {
                    out.push_str(&normalize_directive(&trivia.text, options));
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

/// With `indent_style = tab`, Roslyn formats every trivia span holding comments or
/// directives before a token that starts a line (`ComplexTrivia.ShouldFormat`), changed or
/// not, unless spacing is suppressed there (inside a multi-line initializer and before its
/// `{`).
fn formatted_with_tabs(
    cst: &crate::cst::CstIndex<'_>,
    frozen: &crate::cst::FrozenInitializers,
    i: usize,
    gap: &[SyntaxTrivia],
    text: &str,
    options: &FormatOptions,
) -> bool {
    if options.indent_style != csfmt_config::IndentStyle::Tab
        || i == 0
        || i >= cst.tokens.len()
        || !gap.iter().any(|t| !matches!(t.kind, SyntaxKind::Whitespace | SyntaxKind::EndOfLine))
    {
        return false;
    }
    let token = cst.tokens[i].token;
    if frozen.freezes_gap_before(i)
        && !(token.kind == SyntaxKind::OpenBracket && frozen.is_outer_delimiter(i))
    {
        return false;
    }
    let start = token.range.start;
    let line_start = text[..start].rfind(['\n', '\r']).map_or(0, |p| p + 1);
    line_start > cst.tokens[i - 1].token.range.end
        && text[line_start..start].chars().all(csfmt_syntax::is_horizontal_whitespace)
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

/// A directive as Roslyn's `CSharpStructuredTriviaFormatEngine` formats it in a rewritten
/// span, with the default spacing options (verified with `dotnet format whitespace`):
/// no space between `#` and the keyword (`StructuredTriviaFormattingRule`) nor before the
/// end of the directive, one space between words and around binary operators, none inside
/// parentheses, after `!` or before a comma (`#if (A || B) && !C`,
/// `#line (1, 1) - (1, 100) 5 "a.razor"`, `#pragma warning disable CS1, CS2`). The message
/// of `#region`, `#endregion`, `#error` and `#warning` and a trailing `//` comment (with
/// the whitespace before it) are trivia of the end of the directive: kept as they are.
/// After `#`, an unknown word is a bad directive: one space, the rest kept.
pub(crate) fn normalize_directive<'a>(
    text: &'a str,
    options: &FormatOptions,
) -> std::borrow::Cow<'a, str> {
    use std::borrow::Cow;
    let trimmed = || Cow::Borrowed(text.trim_end_matches([' ', '\t']));
    let Some(body) = text.strip_prefix('#') else {
        return trimmed();
    };
    let body_start = body.trim_start_matches([' ', '\t']);
    let keyword_len = body_start
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(body_start.len());
    let (keyword, rest) = body_start.split_at(keyword_len);
    if keyword.is_empty() {
        return trimmed();
    }
    let normalized = match keyword {
        "region" | "endregion" | "error" | "warning" => {
            if has_message(text) {
                format!("#{keyword}{rest}")
            } else {
                format!("#{keyword}")
            }
        }
        // Anything after `#else` or `#endif` but a comment is skipped text: left alone.
        "else" | "endif"
            if !rest.trim_start_matches([' ', '\t']).is_empty()
                && !rest.trim_start_matches([' ', '\t']).starts_with("//") =>
        {
            return trimmed();
        }
        "define" | "undef" | "if" | "elif" | "else" | "endif" | "nullable" | "pragma"
        | "line" => match normalize_directive_arguments(rest, matches!(keyword, "if" | "elif"), options) {
            Some(args) => format!("#{keyword}{args}"),
            None => return trimmed(),
        },
        _ if rest.starts_with(|c: char| c.is_alphanumeric() || c == '_') => return trimmed(),
        _ if rest.trim().is_empty() => format!("# {keyword}"),
        _ => format!("# {keyword}{rest}"),
    };
    if normalized == text { Cow::Borrowed(text) } else { Cow::Owned(normalized) }
}

/// The tokens after a directive keyword, spaced like Roslyn (see [`normalize_directive`]),
/// with a leading space when there is any; `None` for text it does not recognize. The
/// binary operators of `#if`/`#elif` expressions follow `csharp_space_around_binary_operators`
/// like code (`SpacingFormattingRule`): none around them under `none`, the whitespace as
/// written under `ignore`; their parentheses follow `csharp_space_between_parentheses =
/// expressions` (`ParenthesizedExpression`).
fn normalize_directive_arguments(
    rest: &str,
    expression: bool,
    options: &FormatOptions,
) -> Option<String> {
    // Each token with the whitespace written before it.
    let mut tokens: Vec<(&str, &str)> = Vec::new();
    let mut gap_start = 0;
    let mut comment: Option<&str> = None;
    let mut i = 0;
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
                // The comment keeps the whitespace before it.
                let ws_start = rest[..i].trim_end_matches([' ', '\t']).len();
                comment = Some(&rest[ws_start..]);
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
        tokens.push((&rest[gap_start..start], &rest[start..i]));
        gap_start = i;
    }
    let mut out = String::with_capacity(rest.len());
    let mut previous: Option<&str> = None;
    let binary = |t: &str| matches!(t, "||" | "&&" | "==" | "!=");
    for (gap, token) in tokens {
        // One space everywhere (between words, after a comma, around binary operators)
        // but before a comma or `)` and after `(` or a unary `!`.
        let space = previous
            .is_none_or(|prev| !(token == "," || token == ")" || prev == "(" || prev == "!"));
        let around_binary = space && (binary(token) || previous.is_some_and(binary));
        let within_parens = expression && (token == ")" || previous == Some("("));
        if within_parens {
            if options.space_between_parentheses.expressions {
                out.push(' ');
            }
        } else if around_binary {
            match options.space_around_binary_operators {
                BinaryOperatorSpacing::BeforeAndAfter => out.push(' '),
                BinaryOperatorSpacing::None => {}
                BinaryOperatorSpacing::Ignore => out.push_str(gap),
            }
        } else if space {
            out.push(' ');
        }
        out.push_str(token);
        previous = Some(token);
    }
    if let Some(comment) = comment {
        out.push_str(comment);
    }
    Some(out)
}

/// `#region`, `#endregion`, `#error` and `#warning` with text after the keyword: the text,
/// trailing whitespace included, is the directive's message.
fn has_message(directive: &str) -> bool {
    let text = directive.trim_start().trim_start_matches('#').trim_start();
    let keyword_len = text
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(text.len());
    matches!(&text[..keyword_len], "region" | "endregion" | "error" | "warning")
        && !text[keyword_len..].trim().is_empty()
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

/// An indented documentation comment directly followed by a directive. Roslyn's
/// `CodeShapeAnalyzer` does not reset the line's indentation after a documentation comment
/// (its line breaks are inside the trivia), so the directive looks indented and the span is
/// always reformatted. Not when the comment is at column 0.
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
            && gap[i + 1..]
                .iter()
                .find(|t| {
                    !matches!(
                        t.kind,
                        SyntaxKind::Whitespace | SyntaxKind::EndOfLine | SyntaxKind::XmlDocComment
                    )
                })
                .is_some_and(|t| t.kind == SyntaxKind::PreprocessorDirective)
    })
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
            assert_eq!(normalize_directive(input, &FormatOptions::default()), expected, "{input}");
        }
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
