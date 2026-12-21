//! `#pragma warning disable format` (or `IDE0055`): regions the formatter leaves alone.
//!
//! Like Roslyn, whitespace that touches a region from `#pragma warning disable format` to
//! the matching `#pragma warning restore format` (or the end of the file) keeps its original
//! text, including the indentation of the first line after `restore`. Only `end_of_line`
//! still applies there. A bare `#pragma warning disable` does not suppress formatting.

use csfmt_config::{EndOfLine, FormatOptions};
use csfmt_syntax::{SyntaxKind, SyntaxNode, SyntaxToken};

/// Byte ranges of `source` where formatting is suppressed.
pub(crate) fn suppressed_ranges(root: &SyntaxNode) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut open: Option<usize> = None;
    for token in root.tokens() {
        for trivia in &token.leading_trivia {
            if trivia.kind != SyntaxKind::PreprocessorDirective {
                continue;
            }
            match format_pragma(&trivia.text) {
                Some(true) if open.is_none() => open = Some(trivia.range.start),
                Some(false) => {
                    if let Some(start) = open.take() {
                        ranges.push((start, trivia.range.end));
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(start) = open {
        ranges.push((start, usize::MAX));
    }
    ranges
}

/// `Some(true)` for `#pragma warning disable` naming `format` or `IDE0055`, `Some(false)`
/// for the matching `restore`, `None` otherwise.
fn format_pragma(directive: &str) -> Option<bool> {
    let text = directive.trim_start().strip_prefix('#')?.trim_start();
    let text = text.strip_prefix("pragma")?.trim_start();
    let text = text.strip_prefix("warning")?.trim_start();
    let (disable, rest) = if let Some(rest) = text.strip_prefix("disable") {
        (true, rest)
    } else {
        (false, text.strip_prefix("restore")?)
    };
    let ids = rest.split("//").next().unwrap_or("");
    ids.split(',')
        .map(str::trim)
        .any(|id| id == "format" || id.eq_ignore_ascii_case("IDE0055"))
        .then_some(disable)
}

/// Puts back the original whitespace of `before` wherever it touches a suppressed region.
/// `after` must have the same tokens as `before` (whitespace changes only); otherwise it is
/// returned unchanged.
pub(crate) fn restore_suppressed(
    before: &str,
    after: &str,
    ranges: &[(usize, usize)],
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

    let eol = match options.end_of_line {
        EndOfLine::Preserve => None,
        EndOfLine::Lf => Some("\n"),
        EndOfLine::CrLf => Some("\r\n"),
        EndOfLine::Cr => Some("\r"),
    };
    let mut out = String::with_capacity(after.len());
    let (mut before_end, mut after_end) = (0, 0);
    for (b, a) in before_tokens.iter().zip(&after_tokens) {
        let before_gap = (before_end, b.range.start);
        let touches = ranges
            .iter()
            .any(|&(start, end)| before_gap.0 <= end && before_gap.1 >= start);
        if touches {
            let gap = &before[before_gap.0..before_gap.1];
            match eol {
                Some(eol) => push_with_line_breaks(&mut out, gap, eol),
                None => out.push_str(gap),
            }
        } else {
            out.push_str(&after[after_end..a.range.start]);
        }
        out.push_str(&after[a.range.start..a.range.end]);
        before_end = b.range.end;
        after_end = a.range.end;
    }
    let tail_touches = ranges.iter().any(|&(_, end)| end >= before_end);
    if tail_touches && before_end < before.len() {
        let gap = &before[before_end..];
        match eol {
            Some(eol) => push_with_line_breaks(&mut out, gap, eol),
            None => out.push_str(gap),
        }
    } else {
        out.push_str(&after[after_end..]);
    }
    // `insert_final_newline` is not part of the formatter: keep a final newline it added.
    if after.ends_with('\n') && !out.ends_with('\n') {
        let final_eol = if after.ends_with("\r\n") { "\r\n" } else { "\n" };
        out.push_str(final_eol);
    }
    out
}

fn push_with_line_breaks(out: &mut String, text: &str, eol: &str) {
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str(eol);
            }
            '\n' => out.push_str(eol),
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_format_pragmas() {
        assert_eq!(format_pragma("#pragma warning disable format"), Some(true));
        assert_eq!(format_pragma("#pragma warning restore format"), Some(false));
        assert_eq!(format_pragma("#pragma warning disable CS0168, format // why"), Some(true));
        assert_eq!(format_pragma("# pragma warning disable ide0055"), Some(true));
        assert_eq!(format_pragma("#pragma warning disable"), None);
        assert_eq!(format_pragma("#pragma warning disable CS0168"), None);
        assert_eq!(format_pragma("#pragma warning enable format"), None);
    }
}
