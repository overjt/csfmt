//! Tabs in the whitespace next to comments between two tokens.
//!
//! When Roslyn's trivia formatter rewrites the trivia between two tokens, the whitespace
//! that does not start a line keeps its width (`LineColumnRule` space operation `Preserve`)
//! but is written as spaces. That trivia is rewritten:
//! - on a single line, when a whitespace with a tab comes before the first comment
//!   (`CodeShapeAnalyzer.ShouldFormatSingleLine`);
//! - across lines, with `indent_style = tab`, when a line of it is indented with a tab, or
//!   when the token after it changes column (`ComplexTrivia.ShouldFormat`, then
//!   `WithIndentation`).
//!
//! The width of such a whitespace is measured (`GetLineColumnOfWhitespace`) from the column
//! where the trivia before it *starts* (or the formatted end of the token before the
//! trivia), not where it ends: `int\t/*x*/\t/**/\tc` with tab stops of 4 becomes
//! `int /*x*/    /**/   c`.

use csfmt_config::{FormatOptions, IndentStyle};
use csfmt_syntax::{SyntaxKind, SyntaxTrivia};

use crate::cst::{CstIndex, FrozenInitializers};

/// Rewrites the tabs of `text` (the output of the indentation pass, whose tree is `cst`)
/// that Roslyn turns into spaces. `before` is the text before the whitespace passes (same
/// tokens).
pub(crate) fn expand(
    text: &str,
    cst: &CstIndex<'_>,
    before: &str,
    options: &FormatOptions,
) -> String {
    if !text.contains('\t') || cst.tokens.len() < 2 {
        return text.to_string();
    }
    let tab_width = options.tab_width.max(1);
    let frozen = FrozenInitializers::build(cst);
    let mut original_columns: Option<Option<Vec<usize>>> = None;
    let mut original_gaps: Option<Option<Vec<bool>>> = None;
    // (whitespace range, offset its width is measured from)
    let mut edits: Vec<(usize, usize, usize)> = Vec::new();
    for i in 1..cst.tokens.len() {
        let prev = cst.tokens[i - 1].token;
        let token = cst.tokens[i].token;
        let gap: Vec<&SyntaxTrivia> = prev.trailing_trivia.iter().chain(&token.leading_trivia).collect();
        let is_comment = |t: &SyntaxTrivia| {
            matches!(t.kind, SyntaxKind::SingleLineComment | SyntaxKind::MultiLineComment)
        };
        // A whitespace with a tab that neither starts nor ends a line.
        let candidate = |k: usize| {
            gap[k].kind == SyntaxKind::Whitespace
                && gap[k].text.contains('\t')
                && (k == 0 || gap[k - 1].kind != SyntaxKind::EndOfLine)
                && gap.get(k + 1).is_none_or(|n| n.kind != SyntaxKind::EndOfLine)
        };
        if !gap.iter().any(|t| is_comment(t))
            || !(0..gap.len()).any(candidate)
            // (Spacing is suppressed inside a frozen initializer and before its `{`, not
            // before the `[` of a collection expression.)
            || (frozen.freezes_gap_before(i)
                && !(token.kind == SyntaxKind::OpenBracket && frozen.is_outer_delimiter(i)))
            || cst.is_in_error_node(i - 1)
            || cst.is_in_error_node(i)
        {
            continue;
        }
        let multi_line = gap.iter().any(|t| {
            t.kind == SyntaxKind::EndOfLine
                || (t.kind == SyntaxKind::MultiLineComment && t.text.contains(['\n', '\r']))
        });
        let formatted = if multi_line {
            options.indent_style == IndentStyle::Tab
                || gap.windows(2).any(|w| {
                    w[0].kind == SyntaxKind::EndOfLine
                        && w[1].kind == SyntaxKind::Whitespace
                        && w[1].text.contains('\t')
                })
                || original_gap_formatted(before, cst, i, options, &mut original_gaps)
                || token_moved(text, before, cst, i, options, &mut original_columns)
        } else {
            gap.iter()
                .find(|t| is_comment(t) || (t.kind == SyntaxKind::Whitespace && t.text.contains('\t')))
                .is_some_and(|t| t.kind == SyntaxKind::Whitespace)
        };
        if !formatted {
            continue;
        }
        let mut anchor = Some(prev.range.end);
        for (k, t) in gap.iter().enumerate() {
            match t.kind {
                SyntaxKind::EndOfLine => anchor = None,
                SyntaxKind::Whitespace => {
                    if let Some(from) = anchor.filter(|_| candidate(k)) {
                        edits.push((t.range.start, t.range.end, from));
                    }
                }
                _ => {
                    // After a comment spanning lines the column is not tracked.
                    anchor = (!t.text.contains(['\n', '\r'])).then_some(t.range.start);
                }
            }
        }
    }
    if edits.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for (start, end, from) in edits {
        out.push_str(&text[cursor..start]);
        // `from` precedes `start` with no edit in between: same shift.
        let from_out = out.len() - (start - from);
        let line_start = out[..from_out].rfind('\n').map_or(0, |p| p + 1);
        let column = visual_width(&out[line_start..from_out], 0, tab_width);
        let width = visual_width(&text[start..end], column, tab_width);
        out.extend(std::iter::repeat_n(' ', width));
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}

/// The number of columns `text` takes from column `start` (`ConvertTabToSpace`).
fn visual_width(text: &str, start: usize, tab_width: usize) -> usize {
    text.chars().fold(start, |col, c| {
        if c == '\t' { col + tab_width - col % tab_width } else { col + 1 }
    }) - start
}

/// Whether, in `before`, a line of the trivia before token `i` is indented with a tab or
/// ends with whitespace: `CodeShapeAnalyzer.ShouldFormatMultiLine` then formats that
/// trivia (the indentation pass has already rewritten those lines in `text`).
fn original_gap_formatted(
    before: &str,
    cst: &CstIndex<'_>,
    i: usize,
    options: &FormatOptions,
    original_gaps: &mut Option<Option<Vec<bool>>>,
) -> bool {
    let flags = original_gaps.get_or_insert_with(|| {
        let parse = crate::parse_source(before, options);
        let original = CstIndex::build(parse.syntax());
        let flags: Vec<bool> = (0..original.tokens.len())
            .map(|j| {
                let gap: Vec<&SyntaxTrivia> = j
                    .checked_sub(1)
                    .map(|p| original.tokens[p].token.trailing_trivia.iter())
                    .into_iter()
                    .flatten()
                    .chain(&original.tokens[j].token.leading_trivia)
                    .collect();
                gap.windows(2).any(|w| {
                    (w[0].kind == SyntaxKind::EndOfLine
                        && w[1].kind == SyntaxKind::Whitespace
                        && w[1].text.contains('\t'))
                        || (w[0].kind == SyntaxKind::Whitespace && w[1].kind == SyntaxKind::EndOfLine)
                })
            })
            .collect();
        (flags.len() == cst.tokens.len()).then_some(flags)
    });
    flags.as_ref().and_then(|f| f.get(i).copied()).unwrap_or(false)
}

/// Whether token `i` is at another column than in `before`.
fn token_moved(
    text: &str,
    before: &str,
    cst: &CstIndex<'_>,
    i: usize,
    options: &FormatOptions,
    original_columns: &mut Option<Option<Vec<usize>>>,
) -> bool {
    let tab_width = options.tab_width.max(1);
    let column = |source: &str, offset: usize| {
        let line_start = source[..offset].rfind('\n').map_or(0, |p| p + 1);
        visual_width(&source[line_start..offset], 0, tab_width)
    };
    let original = original_columns.get_or_insert_with(|| {
        let parse = crate::parse_source(before, options);
        let columns: Vec<usize> = parse
            .syntax()
            .tokens()
            .filter(|t| t.kind != SyntaxKind::Eof)
            .map(|t| column(before, t.range.start))
            .collect();
        (columns.len() == cst.tokens.len()).then_some(columns)
    });
    original
        .as_ref()
        .and_then(|columns| columns.get(i))
        .is_some_and(|&c| c != column(text, cst.tokens[i].token.range.start))
}
