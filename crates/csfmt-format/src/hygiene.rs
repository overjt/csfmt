//! Pass 4b: Final file hygiene (`trim_trailing_whitespace`, `end_of_line`,
//! `insert_final_newline`, `charset`) while preserving multiline string literals untouched.

use csfmt_config::{Charset, EndOfLine, FormatOptions};
use csfmt_syntax::{SyntaxKind, SyntaxNode};

use crate::cst::{LineMap, target_eol};

/// Applies final file-level hygiene rules without mutating internal content of multiline
/// string literals (`"""..."""`, `@"..."`, `$@"..."`) or trailing whitespace inside comments.
pub(crate) fn apply_file_hygiene(
    body: &str,
    original_had_bom: bool,
    original_had_trailing_eol: bool,
    root: &SyntaxNode,
    options: &FormatOptions,
) -> String {
    let target_eol = target_eol(body, options);
    let preserve_eol = options.end_of_line == EndOfLine::Preserve;
    let line_map = LineMap::new(body);
    let num_lines = line_map.line_count();

    // Mark lines whose content or trailing EOL sits strictly inside a multiline StringLiteral,
    // and lines ending with a single-line or XML doc comment (Roslyn does not trim comment text).
    let mut protected_content_end = vec![false; num_lines];
    // Roslyn always trims trailing whitespace after a preprocessor directive (but never
    // inside disabled text).
    let mut directive_line = vec![false; num_lines];
    for tok in root.tokens() {
        if tok.kind == SyntaxKind::StringLiteral && !tok.range.is_empty() {
            let start_line = line_map.line_of(tok.range.start);
            let end_line = line_map.line_of(tok.range.end.saturating_sub(1));
            if end_line > start_line {
                // Every line before `end_line` ends inside the string literal: do not trim
                // its trailing spaces.
                for slot in &mut protected_content_end[start_line..end_line] {
                    *slot = true;
                }
            }
        }
        for trivia in tok.leading_trivia.iter().chain(tok.trailing_trivia.iter()) {
            if trivia.kind == SyntaxKind::PreprocessorDirective && !trivia.range.is_empty() {
                directive_line[line_map.line_of(trivia.range.start)] = true;
            }
            if matches!(
                trivia.kind,
                SyntaxKind::SingleLineComment | SyntaxKind::XmlDocComment
            ) && !trivia.range.is_empty()
            {
                let line = line_map.line_of(trivia.range.end.saturating_sub(1));
                protected_content_end[line] = true;
            }
        }
    }

    // A UTF-8 byte order mark is emitted as a leading `U+FEFF`; other encodings get theirs
    // (if any) from the writer.
    let emit_bom = match options.charset {
        Charset::Utf8Bom => true,
        Charset::Utf8 | Charset::Latin1 | Charset::Utf16Le | Charset::Utf16Be => false,
        Charset::Preserve => original_had_bom,
    };

    if body.is_empty() {
        let mut out = String::new();
        if emit_bom {
            out.push('\u{feff}');
        }
        return out;
    }

    // Reconstruct lines from `line_map`. Note: `LineMap` puts an empty trailing entry only if
    // the file was empty; when the file ends with an EOL, `line_map.full_ends.last() == body.len()`
    // and the last line has a non-empty `line_eol`.
    let mut out = String::with_capacity(body.len() + 8);
    if emit_bom {
        out.push('\u{feff}');
    }

    for line in 0..num_lines {
        let content = line_map.line_content(line);
        let orig_eol = line_map.line_eol(line);
        let is_last = line + 1 == num_lines;

        let cleaned = if (options.trim_trailing_whitespace || directive_line[line])
            && !protected_content_end[line]
        {
            content.trim_end_matches([' ', '\t'])
        } else {
            content
        };
        out.push_str(cleaned);

        if !is_last {
            // Like `dotnet format` (a plain text pass), `end_of_line` applies to every line
            // break, including those inside multi-line string literals.
            if preserve_eol {
                out.push_str(orig_eol);
            } else {
                out.push_str(target_eol);
            }
        }
    }

    let should_end_with_eol = match options.insert_final_newline {
        Some(true) => true,
        Some(false) => false,
        None => original_had_trailing_eol,
    };
    if should_end_with_eol {
        let last_orig_eol = line_map.line_eol(num_lines - 1);
        if preserve_eol && !last_orig_eol.is_empty() {
            out.push_str(last_orig_eol);
        } else {
            out.push_str(target_eol);
        }
    }

    out
}
