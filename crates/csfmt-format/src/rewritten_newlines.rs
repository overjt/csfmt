//! Roslyn's line endings in rewritten whitespace.
//!
//! When `end_of_line` is not configured, Roslyn writes every line break of a whitespace span
//! it rewrites with its `NewLine` option, which defaults to the platform newline. A CRLF
//! file formatted on macOS/Linux therefore comes out with LF line breaks exactly where
//! something was reformatted. This pass reproduces that (see
//! [`FormatOptions::rewritten_whitespace_newline`]).
//!
//! Observed rules (SDK 10.0.401):
//! - the span is all trivia between two tokens (the previous token's line break included);
//! - documentation comments, preprocessor directives (with their own line break) and
//!   disabled text split it into segments that are rewritten independently;
//! - when the span holds a documentation comment directly followed by a preprocessor
//!   directive, every segment before that comment is rewritten, changed or not.

use csfmt_config::FormatOptions;
use csfmt_syntax::{SyntaxKind, SyntaxToken, SyntaxTrivia};

/// Rewrites the line breaks of the whitespace spans that differ between `before` (the text
/// given to the whitespace passes) and `after` (their output) with `newline`. Returns
/// `after` unchanged when the token streams do not line up.
pub(crate) fn apply(before: &str, after: &str, newline: &str, options: &FormatOptions) -> String {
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

    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for i in 0..after_tokens.len() {
        let gap = |tokens: &[&SyntaxToken]| -> Vec<SyntaxTrivia> {
            let mut trivia = Vec::new();
            if i > 0 {
                trivia.extend(tokens[i - 1].trailing_trivia.iter().cloned());
            }
            trivia.extend(tokens[i].leading_trivia.iter().cloned());
            trivia
        };
        let old_gap = gap(&before_tokens);
        let new_gap = gap(&after_tokens);
        let old_segments = segments(&old_gap);
        let new_segments = segments(&new_gap);
        let same_shape = old_segments.len() == new_segments.len();
        for (k, new_segment) in new_segments.iter().enumerate() {
            let changed = !same_shape
                || segment_text(&old_gap, &old_segments[k]) != segment_text(&new_gap, new_segment);
            if (changed || new_segment.forced)
                && new_segment.start < new_segment.end
            {
                let first = &new_gap[new_segment.start];
                let last = &new_gap[new_segment.end - 1];
                ranges.push((first.range.start, last.range.end));
            }
        }
    }

    if ranges.is_empty() {
        return after.to_string();
    }
    ranges.sort_unstable();
    let mut out = String::with_capacity(after.len());
    let mut cursor = 0;
    for (start, end) in ranges {
        if start < cursor {
            continue;
        }
        out.push_str(&after[cursor..start]);
        let mut chars = after[start..end].chars().peekable();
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
        cursor = end;
    }
    out.push_str(&after[cursor..]);
    out
}

/// A run of trivia between structured trivia (`[start, end)` indices into the gap).
struct Segment {
    start: usize,
    end: usize,
    forced: bool,
}

fn is_structured(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::XmlDocComment | SyntaxKind::PreprocessorDirective | SyntaxKind::DisabledText
    )
}

fn segments(gap: &[SyntaxTrivia]) -> Vec<Segment> {
    // Roslyn rewrites everything before a documentation comment that is directly followed
    // by a preprocessor directive, from the start of the gap.
    let forced_until = (0..gap.len()).find(|&i| {
        gap[i].kind == SyntaxKind::XmlDocComment && doc_comment_followed_by_directive(gap, i)
    });
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < gap.len() {
        if is_structured(gap[i].kind) {
            out.push(Segment {
                start,
                end: i,
                forced: forced_until.is_some_and(|f| i <= f),
            });
            // A directive's line break is part of it (Roslyn's directive trivia ends with it).
            if gap[i].kind == SyntaxKind::PreprocessorDirective
                && gap.get(i + 1).is_some_and(|t| t.kind == SyntaxKind::EndOfLine)
            {
                i += 1;
            }
            start = i + 1;
        }
        i += 1;
    }
    out.push(Segment {
        start,
        end: gap.len(),
        forced: false,
    });
    out
}

/// Whether the documentation comment starting at `gap[doc]` (possibly spread over several
/// trivia, one per `///` line) is followed by a preprocessor directive.
fn doc_comment_followed_by_directive(gap: &[SyntaxTrivia], doc: usize) -> bool {
    for trivia in &gap[doc + 1..] {
        match trivia.kind {
            SyntaxKind::Whitespace | SyntaxKind::EndOfLine | SyntaxKind::XmlDocComment => {}
            SyntaxKind::PreprocessorDirective => return true,
            _ => return false,
        }
    }
    false
}

fn segment_text(gap: &[SyntaxTrivia], segment: &Segment) -> String {
    gap[segment.start..segment.end]
        .iter()
        .map(|t| t.text.as_str())
        .collect()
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
            apply(before, after, "\n", &options),
            "class C\r\n{\r\n    int a;\n\n    int b;\r\n\r\n    int c;\r\n}\r\n"
        );
    }

    #[test]
    fn segment_forced_is_rewritten() {
        let text = "class C\r\n{\r\n    int a;\r\n\r\n    /// <summary>x</summary>\r\n    /// <remarks>y</remarks>\r\n#if DEBUG\r\n    [Obsolete]\r\n#endif\r\n    int b;\r\n}\r\n";
        let options = FormatOptions {
            preprocessor_symbols: Some(Vec::new()),
            ..FormatOptions::default()
        };
        assert_eq!(
            apply(text, text, "\n", &options),
            "class C\r\n{\r\n    int a;\n\n    /// <summary>x</summary>\r\n    /// <remarks>y</remarks>\r\n#if DEBUG\r\n    [Obsolete]\r\n#endif\r\n    int b;\r\n}\r\n"
        );
    }

    #[test]
    fn everything_before_such_a_doc_comment_is_rewritten_but_not_directive_line_breaks() {
        // Verified with `dotnet format whitespace` on macOS.
        let text = "class C\r\n{\r\n    int b => 1;\r\n#pragma warning restore X\r\n\r\n    /// <summary>x</summary>\r\n#pragma warning disable X\r\n    int c;\r\n}\r\n";
        let options = FormatOptions {
            preprocessor_symbols: Some(Vec::new()),
            ..FormatOptions::default()
        };
        assert_eq!(
            apply(text, text, "\n", &options),
            "class C\r\n{\r\n    int b => 1;\n#pragma warning restore X\r\n\n    /// <summary>x</summary>\r\n#pragma warning disable X\r\n    int c;\r\n}\r\n"
        );
    }
}
