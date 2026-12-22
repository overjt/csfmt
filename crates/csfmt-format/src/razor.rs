//! Lossless Razor (`.razor` / `.cshtml`) formatter for embedded C# `@code { ... }`
//! and `@functions { ... }` blocks.
//!
//! Preserves all HTML and Razor markup outside `@code` / `@functions` blocks byte-for-byte,
//! skips Razor comments (`@* ... *@`) and escaped `@@` sequences, and balances C# braces
//! accurately across strings (regular, verbatim, raw, interpolated), char literals, and comments.

use csfmt_config::{Charset, EndOfLine, FormatOptions};
use csfmt_syntax::{SyntaxError, SyntaxKind, TextRange};

use crate::cst::target_eol;
use crate::{FormatMode, FormatResult, format_str_with_mode};

/// A located `@code { ... }` or `@functions { ... }` block in a Razor document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RazorCodeBlock {
    /// Byte offset of the leading `@` of `@code` / `@functions`.
    directive_start: usize,
    /// Byte offset of the opening `{`.
    open_brace: usize,
    /// Byte offset of the matching closing `}`.
    close_brace: usize,
}

/// Formats all `@code { ... }` and `@functions { ... }` C# blocks in a `.razor` / `.cshtml`
/// source string while preserving every byte outside those blocks verbatim.
pub fn format_razor_str(
    source: &str,
    options: &FormatOptions,
    mode: FormatMode,
) -> FormatResult {
    let blocks = scan_razor_code_blocks(source);
    if blocks.is_empty() {
        return FormatResult {
            formatted: source.to_string(),
            changed: false,
            skipped_auto_generated: false,
            syntax_errors: Vec::new(),
            edits: Vec::new(),
            changes: Vec::new(),
        };
    }

    let eol = target_eol(source, options);
    let mut inner_opts = options.clone();
    inner_opts.end_of_line = match eol {
        "\r\n" => EndOfLine::CrLf,
        "\r" => EndOfLine::Cr,
        _ => EndOfLine::Lf,
    };
    inner_opts.insert_final_newline = Some(false);
    inner_opts.charset = Charset::Preserve;

    let mut replacements: Vec<(usize, usize, String)> = Vec::new();
    let mut all_errors: Vec<SyntaxError> = Vec::new();

    for block in &blocks {
        let inner_start = block.open_brace + 1;
        let inner_end = block.close_brace;
        let raw_inner = &source[inner_start..inner_end];

        if raw_inner.trim().is_empty() {
            continue;
        }

        let base_indent = leading_indent_of_line(source, block.directive_start);
        let (body_offset_in_raw, stripped) = strip_outer_block_edges(raw_inner);
        let wrapper_prefix = format!("partial class __RazorComponent__{eol}{{{eol}");
        let wrapped = format!("{wrapper_prefix}{stripped}{eol}}}");

        let inner_res = format_str_with_mode(&wrapped, &inner_opts, mode);

        // Map syntax errors that fall inside the body back to Razor document offsets.
        let body_start_in_source = inner_start + body_offset_in_raw;
        let prefix_len = wrapper_prefix.len();
        let body_end_in_wrapped = prefix_len + stripped.len();
        for err in inner_res.syntax_errors {
            if err.range.start >= prefix_len && err.range.end <= body_end_in_wrapped {
                let mapped_start = body_start_in_source + (err.range.start - prefix_len);
                let mapped_end = body_start_in_source + (err.range.end - prefix_len);
                all_errors.push(SyntaxError {
                    message: err.message,
                    range: TextRange::new(mapped_start, mapped_end),
                    missing_token: err.missing_token,
                });
            }
        }

        let Some(formatted_body) =
            extract_and_reindent_class_body(&inner_res.formatted, base_indent, eol)
        else {
            continue;
        };

        let replacement = format!("{eol}{formatted_body}{eol}{base_indent}");
        if replacement != raw_inner {
            replacements.push((inner_start, inner_end, replacement));
        }
    }

    if replacements.is_empty() {
        return FormatResult {
            formatted: source.to_string(),
            changed: false,
            skipped_auto_generated: false,
            syntax_errors: all_errors,
            edits: Vec::new(),
            changes: Vec::new(),
        };
    }

    let mut formatted = source.to_string();
    // Apply replacements back-to-front so earlier byte offsets remain valid.
    for (start, end, replacement) in replacements.into_iter().rev() {
        formatted.replace_range(start..end, &replacement);
    }

    let changed = formatted != source;
    let edits = if changed {
        crate::diff::compute_edits(source, &formatted)
    } else {
        Vec::new()
    };

    let changes = if changed {
        let mut tracker = crate::changes::ChangeTracker::default();
        tracker.record_whitespace(source, &formatted);
        tracker.into_changes()
    } else {
        Vec::new()
    };

    FormatResult {
        formatted,
        changed,
        skipped_auto_generated: false,
        syntax_errors: all_errors,
        edits,
        changes,
    }
}

/// Scans `source` for all balanced `@code { ... }` and `@functions { ... }` blocks.
fn scan_razor_code_blocks(source: &str) -> Vec<RazorCodeBlock> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut blocks = Vec::new();
    let mut i = 0;

    while i < len {
        if bytes[i] != b'@' {
            i += 1;
            continue;
        }

        // Skip Razor comments `@* ... *@`.
        if i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len {
                if bytes[i] == b'*' && bytes[i + 1] == b'@' {
                    i += 2;
                    break;
                }
                i += 1;
            }
            if i + 1 >= len {
                break;
            }
            continue;
        }

        // Skip escaped `@@` sequences (e.g. `@@code { ... }`).
        if i + 1 < len && bytes[i + 1] == b'@' {
            i += 2;
            continue;
        }

        // Avoid matching email addresses or identifiers immediately preceding `@`.
        if i > 0 && is_ascii_ident_continue(bytes[i - 1]) {
            i += 1;
            continue;
        }

        let rest = &bytes[i + 1..];
        let kw_len = if starts_with_keyword(rest, b"code") {
            4
        } else if starts_with_keyword(rest, b"functions") {
            9
        } else {
            i += 1;
            continue;
        };

        let mut j = i + 1 + kw_len;
        while j < len && matches!(bytes[j], b' ' | b'\t' | b'\r' | b'\n') {
            j += 1;
        }

        if j < len && bytes[j] == b'{' {
            if let Some(close_brace) = scan_csharp_matching_close_brace(bytes, j) {
                blocks.push(RazorCodeBlock {
                    directive_start: i,
                    open_brace: j,
                    close_brace,
                });
                i = close_brace + 1;
                continue;
            }
            // Unclosed `@code {` block: stop safely rather than corrupting trailing markup.
            break;
        }

        i += 1 + kw_len;
    }

    blocks
}

fn is_ascii_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn starts_with_keyword(bytes: &[u8], kw: &[u8]) -> bool {
    bytes.len() >= kw.len()
        && &bytes[..kw.len()] == kw
        && bytes
            .get(kw.len())
            .is_none_or(|&next| !is_ascii_ident_continue(next))
}

#[derive(Debug, Clone, Copy)]
enum CSharpScanState {
    /// Normal C# code (either the top-level block or inside an interpolation `{ ... }`).
    Code {
        brace_depth: usize,
        /// Number of consecutive `}` required to close this scope when `brace_depth == 1`
        /// (1 for normal blocks & standard interpolations; `dollars` for raw interpolated strings).
        raw_close_braces: usize,
    },
    /// Inside `$"..."`.
    InterpolatedRegular,
    /// Inside `$@"..."` or `@$"..."`.
    InterpolatedVerbatim,
    /// Inside `$"""..."""` (or multi-`$` raw interpolated strings).
    InterpolatedRaw { dollars: usize, quotes: usize },
}

/// Given `open_brace` pointing to `{`, scans C# tokens and returns the byte offset of
/// the matching closing `}`, respecting all C# string literals, char literals, and comments.
fn scan_csharp_matching_close_brace(bytes: &[u8], open_brace: usize) -> Option<usize> {
    let len = bytes.len();
    let mut stack = vec![CSharpScanState::Code {
        brace_depth: 1,
        raw_close_braces: 1,
    }];
    let mut i = open_brace + 1;

    while i < len {
        let top = stack.last_mut()?;

        match *top {
            CSharpScanState::Code {
                ref mut brace_depth,
                raw_close_braces,
            } => {
                let b = bytes[i];
                match b {
                    b'/' if i + 1 < len && bytes[i + 1] == b'/' => {
                        i += 2;
                        while i < len && bytes[i] != b'\n' && bytes[i] != b'\r' {
                            i += 1;
                        }
                    }
                    b'/' if i + 1 < len && bytes[i + 1] == b'*' => {
                        i += 2;
                        while i + 1 < len {
                            if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                                i += 2;
                                break;
                            }
                            i += 1;
                        }
                        if i + 1 >= len && !(i >= 2 && bytes[i - 2] == b'*' && bytes[i - 1] == b'/')
                        {
                            return None;
                        }
                    }
                    b'\'' => {
                        i = skip_char_literal(bytes, i);
                    }
                    b'$' => {
                        // Count leading `$`s for interpolated / raw interpolated strings.
                        let mut dollars = 0;
                        while i + dollars < len && bytes[i + dollars] == b'$' {
                            dollars += 1;
                        }
                        let after_dollars = i + dollars;
                        if dollars == 1
                            && after_dollars + 1 < len
                            && bytes[after_dollars] == b'@'
                            && bytes[after_dollars + 1] == b'"'
                        {
                            i = after_dollars + 2;
                            stack.push(CSharpScanState::InterpolatedVerbatim);
                        } else if after_dollars < len && bytes[after_dollars] == b'"' {
                            let quotes = count_consecutive(bytes, after_dollars, b'"');
                            if quotes >= 3 {
                                i = after_dollars + quotes;
                                stack.push(CSharpScanState::InterpolatedRaw { dollars, quotes });
                            } else if dollars == 1 {
                                i = after_dollars + 1;
                                stack.push(CSharpScanState::InterpolatedRegular);
                            } else {
                                i = after_dollars;
                            }
                        } else {
                            i = after_dollars;
                        }
                    }
                    b'@' if i + 2 < len && bytes[i + 1] == b'$' && bytes[i + 2] == b'"' => {
                        i += 3;
                        stack.push(CSharpScanState::InterpolatedVerbatim);
                    }
                    b'@' if i + 1 < len && bytes[i + 1] == b'"' => {
                        i = skip_verbatim_string(bytes, i);
                    }
                    b'"' => {
                        let quotes = count_consecutive(bytes, i, b'"');
                        if quotes >= 3 {
                            i = skip_raw_string(bytes, i, quotes);
                        } else {
                            i = skip_regular_string(bytes, i);
                        }
                    }
                    b'{' => {
                        *brace_depth += 1;
                        i += 1;
                    }
                    b'}' => {
                        if *brace_depth > 1 {
                            *brace_depth -= 1;
                            i += 1;
                        } else if raw_close_braces == 1 {
                            stack.pop();
                            if stack.is_empty() {
                                return Some(i);
                            }
                            i += 1;
                        } else {
                            let run = count_consecutive(bytes, i, b'}');
                            if run >= raw_close_braces {
                                stack.pop();
                                i += raw_close_braces;
                                if stack.is_empty() {
                                    return Some(i - 1);
                                }
                            } else {
                                i += 1;
                            }
                        }
                    }
                    _ => {
                        i += 1;
                    }
                }
            }
            CSharpScanState::InterpolatedRegular => match bytes[i] {
                b'\\' => {
                    i = (i + 2).min(len);
                }
                b'{' if i + 1 < len && bytes[i + 1] == b'{' => {
                    i += 2;
                }
                b'}' if i + 1 < len && bytes[i + 1] == b'}' => {
                    i += 2;
                }
                b'{' => {
                    i += 1;
                    stack.push(CSharpScanState::Code {
                        brace_depth: 1,
                        raw_close_braces: 1,
                    });
                }
                b'"' => {
                    i += 1;
                    stack.pop();
                }
                _ => {
                    i += 1;
                }
            },
            CSharpScanState::InterpolatedVerbatim => match bytes[i] {
                b'"' if i + 1 < len && bytes[i + 1] == b'"' => {
                    i += 2;
                }
                b'{' if i + 1 < len && bytes[i + 1] == b'{' => {
                    i += 2;
                }
                b'}' if i + 1 < len && bytes[i + 1] == b'}' => {
                    i += 2;
                }
                b'{' => {
                    i += 1;
                    stack.push(CSharpScanState::Code {
                        brace_depth: 1,
                        raw_close_braces: 1,
                    });
                }
                b'"' => {
                    i += 1;
                    stack.pop();
                }
                _ => {
                    i += 1;
                }
            },
            CSharpScanState::InterpolatedRaw { dollars, quotes } => {
                if bytes[i] == b'"' {
                    let run = count_consecutive(bytes, i, b'"');
                    if run >= quotes {
                        i += quotes;
                        stack.pop();
                    } else {
                        i += run;
                    }
                } else if bytes[i] == b'{' {
                    let run = count_consecutive(bytes, i, b'{');
                    i += run;
                    if run >= dollars {
                        stack.push(CSharpScanState::Code {
                            brace_depth: 1,
                            raw_close_braces: dollars,
                        });
                    }
                } else {
                    i += 1;
                }
            }
        }
    }

    None
}

fn count_consecutive(bytes: &[u8], start: usize, target: u8) -> usize {
    let mut n = 0;
    while start + n < bytes.len() && bytes[start + n] == target {
        n += 1;
    }
    n
}

fn skip_char_literal(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i = (i + 2).min(bytes.len()),
            b'\'' => return i + 1,
            b'\n' | b'\r' => return i,
            _ => i += 1,
        }
    }
    bytes.len()
}

fn skip_regular_string(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i = (i + 2).min(bytes.len()),
            b'"' => return i + 1,
            b'\n' | b'\r' => return i,
            _ => i += 1,
        }
    }
    bytes.len()
}

fn skip_verbatim_string(bytes: &[u8], start: usize) -> usize {
    // `start` points at `@`, `start + 1` points at `"`.
    let mut i = start + 2;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                i += 2;
            } else {
                return i + 1;
            }
        } else {
            i += 1;
        }
    }
    bytes.len()
}

fn skip_raw_string(bytes: &[u8], start: usize, quotes: usize) -> usize {
    let mut i = start + quotes;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let run = count_consecutive(bytes, i, b'"');
            if run >= quotes {
                return i + quotes;
            }
            i += run;
        } else {
            i += 1;
        }
    }
    bytes.len()
}

/// Returns the leading horizontal whitespace (`' '` / `'\t'`) of the line containing `offset`.
fn leading_indent_of_line(source: &str, offset: usize) -> &str {
    let bytes = source.as_bytes();
    let mut line_start = offset;
    while line_start > 0 && bytes[line_start - 1] != b'\n' && bytes[line_start - 1] != b'\r' {
        line_start -= 1;
    }
    let mut indent_end = line_start;
    while indent_end < bytes.len() && matches!(bytes[indent_end], b' ' | b'\t') {
        indent_end += 1;
    }
    &source[line_start..indent_end]
}

/// Strips at most one leading whitespace+EOL immediately after `{` and at most one
/// trailing EOL+horizontal-whitespace immediately before `}`, preserving any extra
/// intentional blank lines inside the block. Returns `(start_offset, slice)`.
fn strip_outer_block_edges(raw: &str) -> (usize, &str) {
    let bytes = raw.as_bytes();
    let mut start = 0;

    // Strip leading horizontal spaces followed by a single EOL (if there is no inline code/comment).
    let mut probe = 0;
    while probe < bytes.len() && matches!(bytes[probe], b' ' | b'\t') {
        probe += 1;
    }
    if probe < bytes.len() {
        if bytes[probe] == b'\r' {
            start = if bytes.get(probe + 1) == Some(&b'\n') {
                probe + 2
            } else {
                probe + 1
            };
        } else if bytes[probe] == b'\n' {
            start = probe + 1;
        }
    }

    let mut end = bytes.len();
    // Strip trailing horizontal whitespace on the closing `}` line.
    while end > start && matches!(bytes[end - 1], b' ' | b'\t') {
        end -= 1;
    }
    // Strip at most one trailing EOL immediately before the closing `}` line.
    if end > start && bytes[end - 1] == b'\n' {
        end -= 1;
        if end > start && bytes[end - 1] == b'\r' {
            end -= 1;
        }
    } else if end > start && bytes[end - 1] == b'\r' {
        end -= 1;
    }

    (start, &raw[start..end])
}

/// Extracts the formatted body between `{` and `}` of the synthetic `ClassDeclaration`
/// and prepends `base_indent` to each non-empty line that is not a continuation line
/// of a multiline string literal.
fn extract_and_reindent_class_body(
    formatted_wrapped: &str,
    base_indent: &str,
    eol: &str,
) -> Option<String> {
    let parsed = csfmt_syntax::parse(formatted_wrapped);
    let class_node = parsed
        .syntax()
        .child_nodes()
        .find(|n| n.kind() == SyntaxKind::ClassDeclaration)?;

    let mut open_brace = None;
    let mut close_brace = None;
    for tok in class_node.child_tokens() {
        if tok.kind == SyntaxKind::OpenBrace && open_brace.is_none() {
            open_brace = Some(tok);
        } else if tok.kind == SyntaxKind::CloseBrace {
            close_brace = Some(tok);
        }
    }
    let (open_brace, close_brace) = (open_brace?, close_brace?);
    if open_brace.range.end > close_brace.range.start {
        return None;
    }

    let raw_between = &formatted_wrapped[open_brace.range.end..close_brace.range.start];
    let (rel_start, body_slice) = strip_outer_block_edges(raw_between);
    let body_start_offset = open_brace.range.end + rel_start;

    if base_indent.is_empty() {
        return Some(body_slice.to_string());
    }

    // Collect multiline string literal token byte spans so we never prepend `base_indent`
    // to continuation lines inside verbatim (`@"..."`) or raw (`"""..."""`) strings.
    let multiline_string_spans: Vec<TextRange> = parsed
        .syntax()
        .tokens()
        .filter(|t| {
            t.kind == SyntaxKind::StringLiteral && (t.text.contains('\n') || t.text.contains('\r'))
        })
        .map(|t| t.range)
        .collect();

    let mut out = String::with_capacity(body_slice.len() + base_indent.len() * 8);
    let mut pos = 0usize;
    let body_bytes = body_slice.as_bytes();
    let mut first_line = true;

    while pos <= body_bytes.len() {
        let line_start = pos;
        while pos < body_bytes.len() && body_bytes[pos] != b'\n' && body_bytes[pos] != b'\r' {
            pos += 1;
        }
        let line = &body_slice[line_start..pos];

        if !first_line {
            out.push_str(eol);
        }
        first_line = false;

        let abs_line_start = body_start_offset + line_start;
        let inside_multiline_string = multiline_string_spans
            .iter()
            .any(|r| abs_line_start > r.start && abs_line_start < r.end);

        if !line.is_empty() && !inside_multiline_string {
            out.push_str(base_indent);
        }
        out.push_str(line);

        if pos >= body_bytes.len() {
            break;
        }
        if body_bytes[pos] == b'\r' && body_bytes.get(pos + 1) == Some(&b'\n') {
            pos += 2;
        } else {
            pos += 1;
        }
    }

    Some(out)
}
