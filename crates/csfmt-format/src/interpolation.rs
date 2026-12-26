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
use crate::{FormatMode, TextEdit, format_impl, format_parsed, non_trivia_tokens_match};

/// Wrapper around a hole expression, for parsing only; the expression starts a statement.
const PREFIX: &str = "class __C\n{\n    void __M()\n    {\n        __h = ";
const SUFFIX: &str = ";\n    }\n}\n";

/// The wrapper used to format a hole expression: the expression is assigned to `target` in
/// a statement at two indentation levels, written the way the formatter writes it under
/// `options` (so the formatted wrapper still begins and ends with the same text).
fn wrapper(options: &FormatOptions, target: &str) -> (String, String) {
    let level = options.indent_size.max(1);
    let one = crate::indent::render_indent(level, options);
    let two = crate::indent::render_indent(2 * level, options);
    if options.indent_braces {
        // (`csharp_indent_braces` indents each brace one level past its owner.)
        return (
            format!("class __C\n{one}{{\n{one}void __M()\n{two}{{\n{two}{target} = "),
            format!(";\n{two}}}\n{one}}}\n"),
        );
    }
    (
        format!("class __C\n{{\n{one}void __M()\n{one}{{\n{two}{target} = "),
        format!(";\n{one}}}\n}}\n"),
    )
}

/// The assignment target of the wrapper, as long as it must be for the expression's first
/// token to sit `offset` columns right of the statement, like it does in place: alignment
/// operations (a query's clauses under its `from`) are relative to that token's column.
/// Three columns at least (` = `).
fn wrapper_target(offset: isize) -> String {
    match offset - 3 {
        ..=1 => "h".to_string(),
        2 => "_h".to_string(),
        len => format!("__h{}", "h".repeat(len as usize - 3)),
    }
}

/// The display column after `text` written from column `start` (from 0 after a line break).
fn column_after(start: usize, text: &str, tab_width: usize) -> usize {
    let (mut col, rest) = match text.rfind('\n') {
        Some(i) => (0, &text[i + 1..]),
        None => (start, text),
    };
    let tab = tab_width.max(1);
    for c in rest.chars() {
        col = if c == '\t' { col + tab - col % tab } else { col + 1 };
    }
    col
}

/// Formats the expressions inside the holes of the interpolated strings of `source`, whose
/// tree is `root`. `shared` is the token index of `root`, when the caller has it.
pub(crate) fn format_holes(
    source: &str,
    root: &SyntaxNode,
    shared: Option<&CstIndex<'_>>,
    options: &FormatOptions,
) -> String {
    // (The text is searched first: cheaper than the tokens.)
    let has_candidates =
        source.contains('$') && root.tokens().any(|t| is_interpolated_string(&t.text));
    if !has_candidates {
        return source.to_string();
    }
    let built;
    let cst = match shared {
        Some(cst) => cst,
        None => {
            built = CstIndex::build(root);
            &built
        }
    };
    let frozen = FrozenInitializers::build(cst);
    let line_map = LineMap::new(source);
    let suppressed = if source.contains("pragma") {
        crate::suppression::suppressed_ranges(root)
    } else {
        Vec::new()
    };
    // Spacing is suppressed inside a declaration under
    // `csharp_space_around_declaration_statements = ignore`: its holes too.
    let declarations = crate::spacing::suppressed_declaration_gaps(cst, options, false);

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
        let start_cols =
            column_after(0, &source[line_map.starts[line]..tok.range.start], options.tab_width);
        let columns = HoleColumns {
            base: base_cols,
            start: start_cols,
            statement: statement_indentation(cst, &line_map, source, idx, options.tab_width),
        };
        if let Some(text) = format_string_holes(&tok.text, &columns, options)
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

/// Where an interpolated string sits in the output.
struct HoleColumns {
    /// The indentation of the line where the string starts.
    base: usize,
    /// The column where the string starts.
    start: usize,
    /// The indentation of the statement or member holding the string, when its first token
    /// starts a line: Roslyn's base indentation in the string's holes.
    statement: Option<usize>,
}

/// The indentation of the line where the statement or member declaration holding token
/// `idx` starts, if its first token starts that line.
fn statement_indentation(
    cst: &CstIndex<'_>,
    line_map: &LineMap<'_>,
    source: &str,
    idx: usize,
    tab_width: usize,
) -> Option<usize> {
    let mut node = Some(cst.tokens[idx].parent);
    while let Some(id) = node {
        let kind = cst.nodes[id].kind;
        if kind.is_statement() || kind.is_member_declaration() {
            let start = cst.tokens.get(cst.nodes[id].first_tok)?.token.range.start;
            let before = &source[line_map.starts[line_map.line_of(start)]..start];
            return before
                .chars()
                .all(csfmt_syntax::is_horizontal_whitespace)
                .then(|| column_after(0, before, tab_width));
        }
        node = cst.nodes[id].parent;
    }
    None
}

fn is_interpolated_string(text: &str) -> bool {
    text.starts_with('$') || text.starts_with("@$")
}

/// The token text with every top-level hole formatted (`None` when nothing changes).
fn format_string_holes(text: &str, columns: &HoleColumns, options: &FormatOptions) -> Option<String> {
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
        let new_tail = format_tail(tail);
        // A plain name has nothing to format.
        if new_tail == tail && is_plain_name(expression, options) {
            continue;
        }
        // (The column of the hole's expression in the output.)
        let before = format!("{out}{}", &text[last..hole.start]);
        let hole_cols = column_after(columns.start, &before, options.tab_width);
        let Some(new_expression) =
            format_expression(expression, columns, hole_cols, newline, options)
        else {
            continue;
        };
        out.push_str(&text[last..hole.start]);
        out.push_str(&new_expression);
        out.push_str(&new_tail);
        last = hole.close;
        changed |= new_expression != expression || new_tail != tail;
    }
    out.push_str(&text[last..]);
    changed.then_some(out)
}

/// Whether a hole's expression is one identifier or a member access of identifiers
/// (`x`, `a.B.c`), without whitespace, that `options` do not space (`a . B`). Keywords are left
/// out, contextual ones too.
fn is_plain_name(expression: &str, options: &FormatOptions) -> bool {
    if (options.space_before_dot || options.space_after_dot) && expression.contains('.') {
        return false;
    }
    expression.split('.').all(|name| {
        name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && !SyntaxKind::is_reserved_keyword(name)
            && !SyntaxKind::is_contextual_keyword(name)
    })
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
    columns: &HoleColumns,
    hole_cols: usize,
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
        layout_edge_gap(lead, hole_cols, columns.statement, options)?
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
    let delta = statement_cols - columns.base as isize;
    let body = shift_lines(&trimmed.replace("\r\n", "\n"), delta, "\n", &inner)?;
    let first_cols = column_after(hole_cols, &lead, options.tab_width);
    let target = wrapper_target(first_cols as isize - columns.base as isize);
    let (prefix, suffix) = wrapper(&inner, &target);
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
    // (Symbols only matter to the parser in directives.)
    let formatted = if inner.preprocessor_symbols.is_none() || !wrapped.contains('#') {
        format_parsed(&wrapped, parsed, &inner, FormatMode::Whitespace, false)
    } else {
        format_impl(&wrapped, &inner, FormatMode::Whitespace, false)
    }
    .formatted;
    // (The check parses both texts: only needed when the formatter changed something.)
    if formatted != wrapped && !non_trivia_tokens_match(&wrapped, &formatted) {
        return None;
    }
    let formatted = crate::join_operators(formatted, &inner);
    // The wrapper's own tokens follow the spacing options like the hole's (`void __M ()`,
    // `__h=` under `space_around_binary_operators = none`): the body starts after `__h =`.
    let after_target = formatted.rfind("__M")? + formatted[formatted.rfind("__M")?..].find(&target)? + target.len();
    let after_equals = formatted[after_target..]
        .trim_start_matches([' ', '\t'])
        .strip_prefix('=')?;
    let body = after_equals
        .trim_start_matches([' ', '\t'])
        .strip_suffix(suffix.as_str())?;
    let body = if single_line {
        // A one-line expression stays on one line.
        if body.contains('\n') {
            return None;
        }
        body.to_string()
    } else {
        shift_lines(body, -delta, newline, &inner)?
    };
    let trailing = if keeps_trailing {
        trail.to_string()
    } else if trail.trim().is_empty() {
        String::new()
    } else {
        let end_cols = column_after(hole_cols, &format!("{lead}{body}"), options.tab_width);
        layout_edge_gap(trail, end_cols, columns.statement, options)?
    };
    Some(format!("{lead}{body}{trailing}"))
}

/// An edge gap of a hole that holds a comment, starting at column `start_cols` of the
/// output, as Roslyn's trivia formatter lays it out: the text on the gap's first line stays,
/// a comment starting a later line moves to the column of the token after the gap (which
/// keeps its own column), and with tabs those columns are written with tabs. A `//` comment
/// right below another `//` comment continues its group and takes its column
/// (`CSharpTriviaFormatter`: `PreserveLinesWithFollowingPrecedingIndentation`; a blank line
/// or another kind of comment starts a new group). `None` (leave the hole alone) for a
/// block comment over several lines.
fn layout_edge_gap(
    gap: &str,
    start_cols: usize,
    base_indentation: Option<usize>,
    options: &FormatOptions,
) -> Option<String> {
    if !gap.contains('\n') {
        return Some(gap.to_string());
    }
    if gap.contains("/*") && gap.split("/*").skip(1).any(|c| c.split("*/").next().is_some_and(|c| c.contains('\n'))) {
        return None;
    }
    let lines: Vec<&str> = gap.split('\n').collect();
    let last = lines.len() - 1;
    // Roslyn leaves the trivia as written when each comment starting a line sits at the base
    // indentation, with no tab, no blank line holding whitespace and no whitespace before a
    // line break (`CodeShapeAnalyzer`; with tabs the line of the token after it changes).
    if options.indent_style != csfmt_config::IndentStyle::Tab
        && let Some(base) = base_indentation
        && lines[..last].iter().enumerate().all(|(k, line)| {
            let line = line.strip_suffix('\r').unwrap_or(line);
            let content = line.trim_start_matches([' ', '\t']);
            !line.contains('\t')
                && !line.ends_with(' ')
                && (k == 0 || (!content.is_empty() && line.len() - content.len() == base))
        })
    {
        return Some(gap.to_string());
    }
    let target = indentation_cols(lines[last], options.tab_width);
    // The column of the `//` comment ending the line above, if any.
    let mut group = trailing_line_comment(lines[0]).map(|i| {
        column_after(start_cols, &lines[0][..i], options.tab_width)
    });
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
        if content.is_empty() {
            group = None;
        } else {
            let cols = match group {
                Some(col) if content.starts_with("//") => col,
                _ => target,
            };
            out.push_str(&crate::indent::render_indent(cols, options));
            out.push_str(content);
            group = trailing_line_comment(content).map(|i| column_after(cols, &content[..i], options.tab_width));
        }
        out.push_str(cr);
    }
    Some(out)
}

/// The offset of the `//` comment that ends a line of trivia, if one does.
fn trailing_line_comment(line: &str) -> Option<usize> {
    let mut rest = 0;
    loop {
        let tail = &line[rest..];
        let slash = tail.find("//");
        let block = tail.find("/*");
        match (slash, block) {
            (Some(s), Some(b)) if b < s => rest += b + tail[b..].find("*/")? + 2,
            (Some(s), _) => return Some(rest + s),
            _ => return None,
        }
    }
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
    if !body.contains('\n') {
        return Some(body.to_string());
    }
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

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use csfmt_config::{BinaryOperatorSpacing, IndentStyle};

    /// `format_string_holes` skips these holes: formatting them must not change them.
    #[test]
    fn a_plain_name_is_never_changed() {
        let mut tabs = FormatOptions::default();
        tabs.indent_style = IndentStyle::Tab;
        tabs.preprocessor_symbols = Some(vec!["DEBUG".to_string()]);
        let mut tight = FormatOptions::default();
        tight.indent_braces = true;
        tight.space_around_binary_operators = BinaryOperatorSpacing::None;
        let mut dots = FormatOptions::default();
        dots.space_before_dot = true;
        dots.space_after_dot = true;
        for options in [FormatOptions::default(), tabs, tight, dots] {
            for name in ["x", "_x1", "a.B.c", "Type.Member", "__M", "x.__h", "h"] {
                let spaced = options.space_before_dot && name.contains('.');
                assert_eq!(is_plain_name(name, &options), !spaced, "{name}");
                if spaced {
                    continue;
                }
                let columns = HoleColumns { base: 8, start: 20, statement: Some(8) };
                let formatted = format_expression(name, &columns, 23, "\n", &options);
                assert!(formatted.is_none_or(|f| f == name), "{name}");
            }
        }
        for other in ["", ".", "a.", "a ", "1", "a.1", "this.x", "await.x", "a?.b", "a()", "@a", "é"] {
            assert!(!is_plain_name(other, &FormatOptions::default()), "{other}");
        }
    }
}
