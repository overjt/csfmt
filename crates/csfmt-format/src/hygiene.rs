//! Pass 4b: Final file hygiene (`end_of_line`, `insert_final_newline`, `charset`) while
//! preserving multiline string literals untouched.
//!
//! `trim_trailing_whitespace` is ignored like `dotnet format` ignores it: trailing whitespace
//! in code is removed where Roslyn rewrites the trivia, and the text of comments and string
//! literals keeps it.

use csfmt_config::{Charset, EndOfLine, FormatOptions};

use crate::cst::{LineMap, target_eol};

/// Applies the final file-level rules: line endings, the final newline and the byte order
/// mark.
pub(crate) fn apply_file_hygiene(
    body: &str,
    original_had_bom: bool,
    original_had_trailing_eol: bool,
    options: &FormatOptions,
) -> String {
    let target_eol = target_eol(body, options);
    let preserve_eol = options.end_of_line == EndOfLine::Preserve;
    let line_map = LineMap::new(body);
    let num_lines = line_map.line_count();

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

        out.push_str(content);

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
        // Not configured: the text keeps the final line break it has (`}\n\n   ` loses its
        // last line's indentation to the whitespace passes, not its line break).
        None => original_had_trailing_eol || body.ends_with(['\n', '\r']),
    };
    if options.insert_final_newline == Some(false) {
        // Like dotnet format's final newline formatter, which removes the last line break
        // while the last line is empty: every trailing empty line goes.
        while let Some(rest) = out
            .strip_suffix("\r\n")
            .or_else(|| out.strip_suffix(['\n', '\r']))
        {
            out.truncate(rest.len());
        }
    }
    if should_end_with_eol {
        let last_orig_eol = line_map.line_eol(num_lines - 1);
        if preserve_eol && !last_orig_eol.is_empty() {
            out.push_str(last_orig_eol);
        } else if preserve_eol && let Some(newline) = options.rewritten_whitespace_newline {
            // Like any line break dotnet format adds, an inserted final newline is the
            // platform newline when `end_of_line` is not configured.
            out.push_str(newline);
        } else {
            out.push_str(target_eol);
        }
    }

    out
}
