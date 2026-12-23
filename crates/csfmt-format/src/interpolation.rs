//! Whitespace inside the holes of interpolated strings (`$"{a+b}"` → `$"{a + b}"`).
//!
//! Roslyn formats the expressions of interpolation holes like any other code: whitespace
//! around the expression is removed (`{ x }` → `{x}`), the alignment loses its spaces
//! (`{x , 5}` → `{x,5}`), the format text is left alone, and lines of a multi-line hole
//! are indented from the line where the string starts. The lexer keeps an interpolated
//! string as a single token, so each hole expression is formatted on its own inside a small
//! wrapper document and spliced back.

use csfmt_config::FormatOptions;
use csfmt_syntax::{Recovery, SyntaxKind, SyntaxNode, interpolation_holes};

use crate::cst::{CstIndex, FrozenInitializers, LineMap, apply_edits};
use crate::{FormatMode, TextEdit, format_impl, non_trivia_tokens_match};

/// Wrapper around a hole expression, for parsing only; the expression starts a statement.
const PREFIX: &str = "class __C\n{\n    void __M()\n    {\n        __h = ";
const SUFFIX: &str = ";\n    }\n}\n";

/// The wrapper used to format a hole expression: the expression starts a statement at two
/// indentation levels, written the way the formatter writes it under `options` (so the
/// formatted wrapper still begins and ends with the same text).
fn wrapper(options: &FormatOptions) -> (String, String) {
    let level = options.indent_size.max(1);
    let one = crate::indent::render_indent(level, options);
    let two = crate::indent::render_indent(2 * level, options);
    if options.indent_braces {
        // (`csharp_indent_braces` indents each brace one level past its owner.)
        return (
            format!("class __C\n{one}{{\n{one}void __M()\n{two}{{\n{two}__h = "),
            format!(";\n{two}}}\n{one}}}\n"),
        );
    }
    (
        format!("class __C\n{{\n{one}void __M()\n{one}{{\n{two}__h = "),
        format!(";\n{one}}}\n}}\n"),
    )
}

pub(crate) fn format_holes(source: &str, root: &SyntaxNode, options: &FormatOptions) -> String {
    let has_candidates = root.tokens().any(|t| is_interpolated_string(&t.text));
    if !has_candidates {
        return source.to_string();
    }
    let cst = CstIndex::build(root);
    let frozen = FrozenInitializers::build(&cst);
    let line_map = LineMap::new(source);
    let suppressed = crate::suppression::suppressed_ranges(root);
    // Spacing is suppressed inside a declaration under
    // `csharp_space_around_declaration_statements = ignore`: its holes too.
    let declarations = crate::spacing::suppressed_declaration_gaps(&cst, options, false);

    let mut edits = Vec::new();
    for (idx, entry) in cst.tokens.iter().enumerate() {
        let tok = entry.token;
        if tok.kind != SyntaxKind::StringLiteral
            || !is_interpolated_string(&tok.text)
            || cst.nodes[entry.parent].in_error
            || frozen.freezes_inside(idx)
            || declarations[idx]
            || suppressed
                .iter()
                .any(|&(start, end)| start <= tok.range.start && tok.range.start < end)
        {
            continue;
        }
        let line = line_map.line_of(tok.range.start);
        let line_text = &source[line_map.starts[line]..line_map.content_ends[line]];
        let base_cols = indentation_cols(line_text, options.tab_width);
        if let Some(text) = format_string_holes(&tok.text, base_cols, options)
            && text != tok.text
        {
            edits.push(TextEdit {
                range: tok.range,
                replacement: text,
            });
        }
    }
    if edits.is_empty() {
        return source.to_string();
    }
    apply_edits(source, edits)
}

fn is_interpolated_string(text: &str) -> bool {
    text.starts_with('$') || text.starts_with("@$")
}

/// The token text with every top-level hole formatted (`None` when nothing changes).
fn format_string_holes(text: &str, base_cols: usize, options: &FormatOptions) -> Option<String> {
    let holes = interpolation_holes(text);
    if holes.is_empty() {
        return None;
    }
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let mut changed = false;
    for hole in holes {
        let expression = &text[hole.start..hole.expression_end];
        let tail = &text[hole.expression_end..hole.close];
        let Some(new_expression) = format_expression(expression, base_cols, newline, options)
        else {
            continue;
        };
        let new_tail = format_tail(tail);
        out.push_str(&text[last..hole.start]);
        out.push_str(&new_expression);
        out.push_str(&new_tail);
        last = hole.close;
        changed |= new_expression != expression || new_tail != tail;
    }
    out.push_str(&text[last..]);
    changed.then_some(out)
}

/// `,5:N2` keeps its format text; spaces around the alignment are removed.
fn format_tail(tail: &str) -> String {
    let Some(alignment) = tail.strip_prefix(',') else {
        return tail.to_string();
    };
    match alignment.find(':') {
        Some(colon) => format!(",{}{}", alignment[..colon].trim(), &alignment[colon..]),
        None => format!(",{}", alignment.trim()),
    }
}

/// The formatted hole expression, or `None` to leave the hole alone.
fn format_expression(
    expression: &str,
    base_cols: usize,
    newline: &str,
    options: &FormatOptions,
) -> Option<String> {
    // The gaps between the hole's `{` and the expression's first token, and between its
    // last token and the hole's end, are trivia of those tokens: Roslyn removes their
    // whitespace but leaves a gap holding a comment as written (`{ /* c */x}`, `{x // c\n}`).
    let (lead, trimmed, trail) = split_edge_trivia(expression)?;
    let lead = if lead.trim().is_empty() {
        String::new()
    } else {
        layout_edge_gap(lead, options)?
    };
    let edge_trail = if trail.trim().is_empty() {
        String::new()
    } else {
        layout_edge_gap(trail, options)?
    };
    // (A first token on its own line after a comment would need the hole's layout.)
    if lead.contains('\n') && trimmed.contains('\n') {
        return None;
    }
    let single_line = !trimmed.contains('\n');
    let mut inner = options.clone();
    inner.end_of_line = csfmt_config::EndOfLine::Lf;
    inner.insert_final_newline = Some(true);
    inner.rewritten_whitespace_newline = None;
    inner.generated_code = Some(false);
    // Continuation lines enter the wrapper shifted like the line holding the string, so
    // the formatter sees the same relative layout as in place.
    let statement_cols = 2 * inner.indent_size.max(1) as isize;
    let delta = statement_cols - base_cols as isize;
    let body = shift_lines(&trimmed.replace("\r\n", "\n"), delta, "\n", &inner)?;
    let (prefix, suffix) = wrapper(&inner);
    let wrapped = format!("{prefix}{body}{suffix}");
    // Holes with syntax errors are formatted too, like Roslyn does; but when the expression
    // ends with a missing or skipped token (`{x. }`, `{(a) ) }`), the whitespace before the
    // hole's `}` is a gap Roslyn leaves as written.
    let body_end = prefix.len() + body.len();
    let parsed = csfmt_syntax::parse(&wrapped);
    // A hole whose text holds more than one statement (`{\""); F(); }` in a broken string) is
    // not an expression: Roslyn's parser stops at the first error and keeps the rest of the
    // hole as skipped tokens, which the formatter leaves as written.
    if !parsed.errors().is_empty() && has_top_level_semicolon(&parsed, prefix.len(), body_end) {
        return None;
    }
    let keeps_trailing = parsed.errors().iter().any(|e| {
        (e.recovery == Recovery::MissingToken && e.range.start == body_end)
            || (e.recovery == Recovery::SkippedToken && e.range.end == body_end)
    });
    let trailing = if keeps_trailing { trail } else { edge_trail.as_str() };
    let formatted = format_impl(&wrapped, &inner, FormatMode::Whitespace, false).formatted;
    if !non_trivia_tokens_match(&wrapped, &formatted) {
        return None;
    }
    let formatted = crate::join_operators(formatted, &inner);
    // The wrapper's own tokens follow the spacing options like the hole's (`void __M ()`,
    // `__h=` under `space_around_binary_operators = none`): the body starts after `__h =`.
    let after_target = formatted.find("__h")? + "__h".len();
    let after_equals = formatted[after_target..]
        .trim_start_matches([' ', '\t'])
        .strip_prefix('=')?;
    let body = after_equals
        .trim_start_matches([' ', '\t'])
        .strip_suffix(suffix.as_str())?;
    if single_line {
        // A one-line expression stays on one line.
        return (!body.contains('\n')).then(|| format!("{lead}{body}{trailing}"));
    }
    shift_lines(body, -delta, newline, &inner).map(|body| format!("{lead}{body}{trailing}"))
}

/// An edge gap of a hole that holds a comment, as Roslyn's trivia formatter lays it out: the
/// text on the gap's first line stays, a comment starting a later line moves to the column
/// of the token after the gap (which keeps its own column), and with tabs those columns
/// are written with tabs. `None` (leave the hole alone) for a comment line that continues a
/// trailing comment (aligned to it) or a block comment over several lines.
fn layout_edge_gap(gap: &str, options: &FormatOptions) -> Option<String> {
    if !gap.contains('\n') {
        return Some(gap.to_string());
    }
    if gap.contains("/*") && gap.split("/*").skip(1).any(|c| c.split("*/").next().is_some_and(|c| c.contains('\n'))) {
        return None;
    }
    let lines: Vec<&str> = gap.split('\n').collect();
    let last = lines.len() - 1;
    let target = indentation_cols(lines[last], options.tab_width);
    let mut out = String::with_capacity(gap.len());
    out.push_str(lines[0]);
    for (k, line) in lines.iter().enumerate().skip(1) {
        out.push('\n');
        if k == last {
            out.push_str(&crate::indent::render_indent(target, options));
            break;
        }
        let (body, cr) = line.strip_suffix('\r').map_or((*line, ""), |b| (b, "\r"));
        let content = body.trim_start_matches([' ', '\t']);
        if !content.is_empty() {
            if k == 1 && !lines[0].trim().is_empty() {
                return None;
            }
            out.push_str(&crate::indent::render_indent(target, options));
            out.push_str(content);
        }
        out.push_str(cr);
    }
    Some(out)
}

/// Splits a hole expression into the trivia before its first token, the text from its first
/// token to the end of its last one, and the trivia after it (`None` without tokens).
fn split_edge_trivia(expression: &str) -> Option<(&str, &str, &str)> {
    let wrapper = format!("{PREFIX}{expression}{SUFFIX}");
    let parsed = csfmt_syntax::parse(&wrapper);
    let end = PREFIX.len() + expression.len();
    let tokens: Vec<_> = parsed
        .syntax()
        .tokens()
        .filter(|t| t.range.start >= PREFIX.len() && t.range.end <= end && !t.range.is_empty())
        .map(|t| t.range)
        .collect();
    let first = tokens.first()?.start - PREFIX.len();
    let last = tokens.last()?.end - PREFIX.len();
    Some((&expression[..first], &expression[first..last], &expression[last..]))
}

/// `true` when a `;` outside any brackets lies in `start..end` of the parsed wrapper.
fn has_top_level_semicolon(parsed: &csfmt_syntax::Parse, start: usize, end: usize) -> bool {
    let mut depth = 0isize;
    for token in parsed.syntax().tokens() {
        if token.range.start < start || token.range.end > end {
            continue;
        }
        match token.kind {
            SyntaxKind::OpenParen | SyntaxKind::OpenBracket | SyntaxKind::OpenBrace => depth += 1,
            SyntaxKind::CloseParen | SyntaxKind::CloseBracket | SyntaxKind::CloseBrace => depth -= 1,
            SyntaxKind::Semicolon if depth <= 0 => return true,
            _ => {}
        }
    }
    false
}

/// Shifts the lines after the first of a hole expression by `delta` columns, except lines
/// that start inside a multi-line token; `None` if a line would move left of column 0.
fn shift_lines(body: &str, delta: isize, newline: &str, options: &FormatOptions) -> Option<String> {
    let wrapper = format!("{PREFIX}{body}{SUFFIX}");
    let parsed = csfmt_syntax::parse(&wrapper);
    let tokens = parsed.syntax().tokens().map(|t| t.range).collect::<Vec<_>>();
    let inside_token = |pos: usize| tokens.iter().any(|r| r.start < pos && pos < r.end);

    let mut out = String::with_capacity(body.len());
    let mut pos = PREFIX.len();
    for (i, line) in body.split('\n').enumerate() {
        if i > 0 {
            out.push_str(newline);
            if !inside_token(pos) && !line.trim().is_empty() {
                let cols = indentation_cols(line, options.tab_width) as isize + delta;
                if cols < 0 {
                    return None;
                }
                out.push_str(&crate::indent::render_indent(cols as usize, options));
                out.push_str(line.trim_start_matches([' ', '\t']));
                pos += line.len() + 1;
                continue;
            }
        }
        out.push_str(line);
        pos += line.len() + 1;
    }
    Some(out)
}

fn indentation_cols(line: &str, tab_width: usize) -> usize {
    let mut cols = 0;
    for c in line.chars() {
        match c {
            ' ' => cols += 1,
            '\t' => cols += tab_width.max(1) - cols % tab_width.max(1),
            _ => break,
        }
    }
    cols
}
