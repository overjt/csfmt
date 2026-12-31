//! `FormatMode::CodeStyle`: what `dotnet format style` does to a document.
//!
//! `dotnet format style` runs only the formatters of the `CodeStyle` category
//! (`CodeFormatter.s_codeFormatters` filtered by `FixCategory`), in this order:
//!
//! 1. `OrganizeImportsFormatter`, only when `dotnet_sort_system_directives_first` or
//!    `dotnet_separate_import_directive_groups` is set for the document. When organizing
//!    changes the document, `EndOfLineFormatter` then rewrites **every** line break of the
//!    document to `end_of_line` (when set): Roslyn's organizer ignores that option
//!    (roslyn#44136), so dotnet fixes the line ends of the whole organized document.
//! 2. The IDE code-style analyzers whose severity reaches `--severity`, with their code
//!    fixes. A fix replaces syntax nodes and Roslyn's code-action cleanup formats only the
//!    whitespace around the changed nodes (elastic trivia / `Formatter.Annotation`), with
//!    the `end_of_line` newline (the platform newline when unset).
//!
//! The whitespace, end-of-line, final-newline and charset formatters belong to the
//! `Whitespace` category and do not run: the rest of the file keeps its bytes.

use csfmt_config::{EndOfLine, FormatOptions};
use csfmt_syntax::SyntaxKind;

use crate::changes::ChangeTracker;
use crate::{FormatMode, organize_imports, parse_source, style};

/// Applies `dotnet format style` to `body` (a document without its BOM).
pub(crate) fn format_code_style(
    body: &str,
    options: &FormatOptions,
    tracker: &mut ChangeTracker,
) -> String {
    let mut current = body.to_string();

    // 1. OrganizeImportsFormatter.
    if options.import_ordering_configured {
        let parse = parse_source(&current, options);
        let fallback = fallback_newline(options);
        let organized =
            organize_imports::organize_imports(&current, parse.syntax(), parse.errors(), options, fallback);
        if organized != current {
            let next = match configured_eol(options) {
                Some(eol) => normalize_line_endings(&organized, eol),
                None => organized,
            };
            tracker.record_rule(&current, &next, "IMPORTS", "Fix imports ordering.");
            current = next;
        }
    }

    // 2. Code-style analyzers and their fixes.
    code_style_fixes(&current, options, Some(tracker))
}

/// The code-style fixes alone (not on trees with syntax errors: the rules rewrite text and
/// need a reliable tree; nor on a text holding the fixes' elastic marks).
pub(crate) fn code_style_fixes(
    body: &str,
    options: &FormatOptions,
    tracker: Option<&mut ChangeTracker>,
) -> String {
    if !parse_source(body, options).errors().is_empty() || has_elastic_marks(body) {
        return body.to_string();
    }
    style::apply_style_rules(body, options, tracker)
}

/// `end_of_line` as `EndOfLineFormatter.TryGetEndOfLine` reads it.
fn configured_eol(options: &FormatOptions) -> Option<&'static str> {
    match options.end_of_line {
        EndOfLine::Lf => Some("\n"),
        EndOfLine::CrLf => Some("\r\n"),
        EndOfLine::Cr => Some("\r"),
        EndOfLine::Preserve => None,
    }
}

/// The newline Roslyn writes when it creates line breaks: `end_of_line`, else the platform
/// newline (`Environment.NewLine`).
pub(crate) fn fallback_newline(options: &FormatOptions) -> &'static str {
    configured_eol(options)
        .or(options.rewritten_whitespace_newline)
        .unwrap_or(if cfg!(windows) { "\r\n" } else { "\n" })
}

/// `EndOfLineFormatter`: every line break of `SourceText` (`\r\n`, `\r`, `\n`, U+0085,
/// U+2028, U+2029) becomes `eol`.
pub(crate) fn normalize_line_endings(text: &str, eol: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 32);
    let mut chars = text.char_indices().peekable();
    while let Some((_, c)) = chars.next() {
        match c {
            '\r' => {
                if chars.peek().is_some_and(|&(_, n)| n == '\n') {
                    chars.next();
                }
                out.push_str(eol);
            }
            '\n' | '\u{85}' | '\u{2028}' | '\u{2029}' => out.push_str(eol),
            c => out.push(c),
        }
    }
    out
}

/// Marks a code fix writes into its text, in the gap between two tokens: the next token's
/// leading trivia is elastic ([`ELASTIC_LEADING`], written right before that token) or the
/// previous token's trailing trivia is ([`ELASTIC_TRAILING`], right after it). Unicode
/// noncharacters, reserved for internal use: [`format_fix`] removes them.
pub(crate) const ELASTIC_LEADING: char = '\u{FDD0}';
pub(crate) const ELASTIC_TRAILING: char = '\u{FDD1}';

/// A token a fix creates (`SyntaxFactory.Token`): elastic trivia on both sides.
pub(crate) fn new_token(text: &str) -> String {
    format!("{ELASTIC_LEADING}{text}{ELASTIC_TRAILING}")
}

/// The text holds an elastic mark (code-style fixes do not run on such a document).
pub(crate) fn has_elastic_marks(text: &str) -> bool {
    text.contains([ELASTIC_LEADING, ELASTIC_TRAILING])
}

/// The cleanup of a Roslyn code fix (`CodeAction.CleanupDocumentAsync`) on `marked`, the
/// fix's text with its elastic marks: it formats the nodes annotated with
/// `Formatter.Annotation` (`formatted_nodes`, byte ranges of `marked`: the gap before each
/// token that starts in one, and the gap before the first token after it, as the formatter
/// formats from the token before a span to the token after it) and the tokens with elastic
/// trivia (`SyntaxAnnotation.ElasticAnnotation`). Formatting a token formats the
/// gaps on both of its sides (the span from the previous token to the next one); a gap
/// with elastic trivia takes the formatter's whitespace, and any other formatted gap keeps
/// its text unless formatting changes it. Every other gap keeps its text.
///
/// A formatted gap is written with Roslyn's newline ([`fallback_newline`]); after a `}`
/// with elastic trailing trivia that ends a line, `ElasticTriviaFormattingRule` adds a blank
/// line before what follows (`LineBreaksAfterCloseBrace`), unless that is `}`, `else`,
/// `catch`, `finally`, the `while` of a `do` or the end of the file; blank lines beyond that
/// go (the operation is `ForceLines`).
///
/// The gap before the first token at or after each `pinned` offset (of `marked`) keeps the
/// line breaks and comments the fix wrote (it lays them out as the cleanup does), with the
/// formatter's indentation.
pub(crate) fn format_fix(
    marked: &str,
    options: &FormatOptions,
    formatted_nodes: &[(usize, usize)],
    pinned: &[usize],
) -> String {
    format_fix_keeping(marked, options, formatted_nodes, pinned, &[], &[])
}

/// [`format_fix`], where the gap before the first token at or after each `kept` offset (of
/// `marked`) keeps the text the fix wrote: the fix lays it out as the cleanup does, where
/// csfmt's formatter, which lays out the whole document, would not.
///
/// The `pinned` gaps before the tokens at the `outdented` offsets are `indent_size -
/// tab_width` columns less deep with `indent_size = tab` (see
/// `expression_body::expression_body_text`).
pub(crate) fn format_fix_keeping(
    marked: &str,
    options: &FormatOptions,
    formatted_nodes: &[(usize, usize)],
    pinned: &[usize],
    kept: &[usize],
    outdented: &[usize],
) -> String {
    // The text without its marks, the marks (offset in that text, leading?) and the offsets
    // of `marked` mapped to it.
    let mut after = String::with_capacity(marked.len());
    let mut marks: Vec<(usize, bool)> = Vec::new();
    let mut removed: Vec<usize> = Vec::new();
    for (i, c) in marked.char_indices() {
        if c == ELASTIC_LEADING || c == ELASTIC_TRAILING {
            marks.push((after.len(), c == ELASTIC_LEADING));
            removed.push(i);
        } else {
            after.push(c);
        }
    }
    let unmark = |p: usize| p - removed.partition_point(|&r| r < p) * ELASTIC_LEADING.len_utf8();
    let formatted_nodes: Vec<(usize, usize)> =
        formatted_nodes.iter().map(|&(s, e)| (unmark(s), unmark(e))).collect();
    let pinned: Vec<usize> = pinned.iter().map(|&p| unmark(p)).collect();
    let kept: Vec<usize> = kept.iter().map(|&p| unmark(p)).collect();
    let outdented: Vec<usize> = outdented.iter().map(|&p| unmark(p)).collect();
    if marks.is_empty() && formatted_nodes.is_empty() {
        return after;
    }

    let Some(tokens) = tokens_and_gaps(&after, options) else {
        return after;
    };
    let n = tokens.tokens.len();
    let mut gaps = vec![GapFlags::default(); n + 1];
    for &(pos, leading) in &marks {
        let k = tokens.ranges.partition_point(|r| r.1 <= pos);
        gaps[k].elastic = true;
        // The token that carries the mark: its gaps on both sides are formatted.
        let token = if leading { k } else { k.wrapping_sub(1) };
        if token < n {
            gaps[token].touched = true;
            gaps[token + 1].touched = true;
        }
        if !leading {
            gaps[k].trailing = true;
        }
    }
    for &(s, e) in &formatted_nodes {
        let first = tokens.ranges.partition_point(|r| r.0 < s);
        let after_last = tokens.ranges.partition_point(|r| r.0 < e);
        for g in &mut gaps[first..=after_last] {
            g.touched = true;
        }
    }
    if !gaps.iter().any(|g| g.touched) {
        return after;
    }
    let gap_of = |p: usize| tokens.ranges.partition_point(|r| r.0 < p);
    for &p in &pinned {
        gaps[gap_of(p)].pinned = true;
    }
    for &p in &kept {
        gaps[gap_of(p)].touched = false;
    }
    if options.indent_size_is_tab {
        for &p in &outdented {
            gaps[gap_of(p)].outdented = true;
        }
    }
    write_formatted_gaps(&after, &tokens, options, &gaps)
}

/// What [`format_fix`] does with the gap before a token (or after the last one).
#[derive(Clone, Copy, Default)]
struct GapFlags {
    /// Formatted.
    touched: bool,
    /// Holds elastic trivia.
    elastic: bool,
    /// The elastic trivia is the previous token's trailing trivia.
    trailing: bool,
    /// Keeps the line breaks and comments the fix wrote, with the formatter's indentation.
    pinned: bool,
    /// Pinned, and outdented with `indent_size = tab`.
    outdented: bool,
}

/// `after` with the gaps `touched` formatted ([`format_fix`]).
fn write_formatted_gaps(
    after: &str,
    after_tokens: &TokensAndGaps,
    options: &FormatOptions,
    gaps: &[GapFlags],
) -> String {
    let n = after_tokens.tokens.len();
    let mut ws_options = options.clone();
    // Only the gaps are taken from this run: the file's own final newline and encoding
    // stay as they are.
    ws_options.insert_final_newline = None;
    ws_options.charset = csfmt_config::Charset::Preserve;
    let formatted = crate::format_impl(after, &ws_options, FormatMode::Whitespace, true).formatted;
    let formatted = formatted.strip_prefix('\u{feff}').unwrap_or(&formatted).to_string();
    let Some(formatted_tokens) = tokens_and_gaps(&formatted, options) else {
        return after.to_string();
    };
    if formatted_tokens.tokens.len() != n {
        return after.to_string();
    }
    let newline = fallback_newline(options);

    let mut out = String::with_capacity(after.len() + 64);
    for (k, &g) in gaps.iter().enumerate() {
        let a_text = after_tokens.gap_text(after, k);
        if g.pinned {
            // The fix's lines, with the indentation the formatter gives the token and the
            // comments before it.
            let mut gap = with_formatted_indentation(a_text, formatted_tokens.gap_text(&formatted, k));
            if g.outdented {
                gap = outdent_lines(&gap, options.indent_size.saturating_sub(options.tab_width), options);
            }
            // A gap the formatter changes is rebuilt: its line breaks take the newline.
            if gap != a_text || rebuilds_complex_gap(options, a_text, after_tokens.keeps_layout(k)) {
                out.push_str(&rewrite_newlines(&gap, newline, a_text));
            } else {
                out.push_str(&gap);
            }
        } else if g.touched {
            let f_text = formatted_tokens.gap_text(&formatted, k);
            let mut gap = if g.elastic
                || rebuilds_complex_gap(options, a_text, after_tokens.keeps_layout(k))
                || normalize_line_endings(f_text, "\n") != normalize_line_endings(a_text, "\n")
            {
                rewrite_newlines(f_text, newline, a_text)
            } else {
                a_text.to_string()
            };
            if k > 0 && g.trailing && after_tokens.tokens[k - 1].1 == "}" {
                let next = after_tokens.tokens.get(k).map(|t| t.1.as_str());
                let next_is_do_while = next == Some("while") && closes_do_body(after_tokens, k - 1);
                if next_is_do_while {
                    // `LineBreaksAfterCloseBrace`: one line break before the `while` of a
                    // `do` (no user option covers it).
                    gap = ensure_line_break(&gap, newline, line_indentation(&out));
                    gap = with_line_breaks(gap, 1, newline);
                } else if matches!(next, Some("}" | "else" | "catch" | "finally")) {
                    gap = with_line_breaks(gap, 1, newline);
                } else if next.is_some() {
                    gap = with_line_breaks(ensure_blank_line(&gap, newline), 2, newline);
                }
            }
            out.push_str(&gap);
        } else {
            out.push_str(a_text);
        }
        if k < n {
            let (s, e) = after_tokens.ranges[k];
            out.push_str(&after[s..e]);
        }
    }
    out
}

/// Formats the nodes of `text` at `ranges` (nodes a fix annotates with
/// `Formatter.Annotation` and whose trivia it keeps, none of it elastic): the gap before
/// each token that starts in a range is formatted, and rewritten (with Roslyn's newline)
/// only when formatting changes it, or when it holds comments, ends a line and the file
/// indents with tabs. Every other gap keeps its text.
pub(crate) fn format_spans(text: &str, options: &FormatOptions, ranges: &[(usize, usize)]) -> String {
    let Some(tokens) = tokens_and_gaps(text, options) else {
        return text.to_string();
    };
    let n = tokens.tokens.len();
    let touched: Vec<bool> = (0..=n)
        .map(|k| {
            let start = tokens.ranges.get(k).map_or(text.len(), |r| r.0);
            ranges.iter().any(|&(s, e)| s <= start && start < e)
        })
        .collect();
    if !touched.iter().any(|&t| t) {
        return text.to_string();
    }
    let mut ws_options = options.clone();
    ws_options.insert_final_newline = None;
    ws_options.charset = csfmt_config::Charset::Preserve;
    let formatted = crate::format_impl(text, &ws_options, FormatMode::Whitespace, true).formatted;
    let formatted = formatted.strip_prefix('\u{feff}').unwrap_or(&formatted).to_string();
    let Some(formatted_tokens) = tokens_and_gaps(&formatted, options) else {
        return text.to_string();
    };
    if formatted_tokens.tokens.len() != n {
        return text.to_string();
    }
    let newline = fallback_newline(options);
    let mut out = String::with_capacity(text.len() + 64);
    for (k, &touched) in touched.iter().enumerate() {
        let a_text = tokens.gap_text(text, k);
        let f_text = formatted_tokens.gap_text(&formatted, k);
        if touched
            && (rebuilds_complex_gap(options, a_text, tokens.keeps_layout(k))
                || normalize_line_endings(f_text, "\n") != normalize_line_endings(a_text, "\n"))
        {
            out.push_str(&rewrite_newlines(f_text, newline, a_text));
        } else {
            out.push_str(a_text);
        }
        if k < n {
            let (s, e) = tokens.ranges[k];
            out.push_str(&text[s..e]);
        }
    }
    out
}

/// `gap` with every line after a line break `cols` columns less deep.
fn outdent_lines(gap: &str, cols: usize, options: &FormatOptions) -> String {
    let tab = options.tab_width.max(1);
    let mut out = String::with_capacity(gap.len());
    for (i, line) in gap.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let ws_len = if i == 0 { 0 } else { line.len() - line.trim_start_matches([' ', '\t']).len() };
        let width = line[..ws_len].chars().fold(0, |c, ch| if ch == '\t' { c - c % tab + tab } else { c + 1 });
        if ws_len > 0 {
            out.push_str(&crate::indent::render_indent(width.saturating_sub(cols), options));
        }
        out.push_str(&line[ws_len..]);
    }
    out
}

/// A formatted gap with comments or directives that ends a line is always rebuilt when the
/// file indents with tabs (`ComplexTrivia.ShouldFormat`): its line breaks are rewritten with
/// the configured newline even when its layout is already right. Not before a token inside an
/// initializer or a collection expression (`keeps_layout`), whose lines the formatter leaves
/// as written.
fn rebuilds_complex_gap(options: &FormatOptions, gap: &str, keeps_layout: bool) -> bool {
    !keeps_layout
        && options.indent_style == csfmt_config::IndentStyle::Tab
        && gap.contains(['\n', '\r'])
        && (gap.contains("//") || gap.contains("/*") || gap.contains('#'))
}

/// `gap` with the indentation of its lines that hold a comment or end at the next token
/// taken, in order, from the same lines of `formatted`, the formatter's text for the gap.
fn with_formatted_indentation(gap: &str, formatted: &str) -> String {
    let parts: Vec<&str> = gap.split('\n').collect();
    let f_parts: Vec<&str> = formatted.split('\n').collect();
    if parts.len() < 2 || f_parts.len() < 2 {
        return gap.to_string();
    }
    let indentation = |line: &str| line.len() - line.trim_start_matches([' ', '\t']).len();
    let has_text = |line: &str| !line.trim().is_empty();
    let mut f_text_lines = f_parts[1..f_parts.len() - 1].iter().filter(|l| has_text(l));
    let f_last = f_parts[f_parts.len() - 1];
    let mut out = String::with_capacity(gap.len());
    out.push_str(parts[0]);
    for (i, part) in parts.iter().enumerate().skip(1) {
        out.push('\n');
        let source = if i == parts.len() - 1 {
            Some(f_last)
        } else if has_text(part) {
            f_text_lines.next().copied()
        } else {
            None
        };
        match source {
            Some(f) => {
                out.push_str(&f[..indentation(f)]);
                out.push_str(&part[indentation(part)..]);
            }
            None => out.push_str(part),
        }
    }
    out
}

struct TokensAndGaps {
    tokens: Vec<(SyntaxKind, String)>,
    /// Byte range of each token.
    ranges: Vec<(usize, usize)>,
    /// Kind of the parent node of each `}`-ish token's enclosing statement (for `do`).
    parents: Vec<SyntaxKind>,
    /// Whether each token lies in an initializer or a collection expression (and not in a
    /// statement nested in it).
    in_initializer: Vec<bool>,
}

impl TokensAndGaps {
    /// Whether the formatter leaves the line of token `k` as written: a token in an
    /// initializer or a collection expression keeps its indentation and line breaks.
    fn keeps_layout(&self, k: usize) -> bool {
        self.in_initializer.get(k).copied().unwrap_or(false)
    }

    /// Gap `k`: the text before token `k` (after the previous one); `k == len` is the text
    /// after the last token.
    fn gap_text<'a>(&self, text: &'a str, k: usize) -> &'a str {
        let start = if k == 0 { 0 } else { self.ranges[k - 1].1 };
        let end = self.ranges.get(k).map_or(text.len(), |r| r.0);
        &text[start..end]
    }
}

/// The tokens of `text` (without the end-of-file token) and their ranges.
fn tokens_and_gaps(text: &str, options: &FormatOptions) -> Option<TokensAndGaps> {
    let parse = parse_source(text, options);
    let mut tokens = Vec::new();
    let mut ranges = Vec::new();
    let mut parents = Vec::new();
    let mut in_initializer = Vec::new();
    collect_tokens(
        parse.syntax(),
        SyntaxKind::CompilationUnit,
        false,
        &mut tokens,
        &mut ranges,
        &mut (&mut parents, &mut in_initializer),
    );
    Some(TokensAndGaps { tokens, ranges, parents, in_initializer })
}

fn collect_tokens(
    node: &csfmt_syntax::SyntaxNode,
    parent: SyntaxKind,
    in_initializer: bool,
    tokens: &mut Vec<(SyntaxKind, String)>,
    ranges: &mut Vec<(usize, usize)>,
    flags: &mut (&mut Vec<SyntaxKind>, &mut Vec<bool>),
) {
    let in_initializer = match node.kind() {
        SyntaxKind::InitializerExpression
        | SyntaxKind::AnonymousObjectCreationExpression
        | SyntaxKind::CollectionExpression => true,
        k if k == SyntaxKind::Block || k.is_statement() => false,
        _ => in_initializer,
    };
    for child in node.children() {
        if let Some(n) = child.as_node() {
            collect_tokens(n, node.kind(), in_initializer, tokens, ranges, flags);
        } else if let Some(t) = child.as_token() {
            if t.kind == SyntaxKind::Eof || t.range.start == t.range.end {
                continue;
            }
            tokens.push((t.kind, t.text.clone()));
            ranges.push((t.range.start, t.range.end));
            // A block's `}`: record the block's parent (`DoStatement` for `do { } while`).
            flags.0.push(if node.kind() == SyntaxKind::Block { parent } else { node.kind() });
            flags.1.push(in_initializer);
        }
    }
}

/// The `}` at `index` closes the body of a `do` statement.
fn closes_do_body(tokens: &TokensAndGaps, index: usize) -> bool {
    tokens.parents.get(index) == Some(&SyntaxKind::DoStatement)
}

/// Writes every line break of `gap` outside comments with `newline`, but those of the
/// documentation comment and directive lines, which keep their `original` line breaks.
fn rewrite_newlines(gap: &str, newline: &str, original: &str) -> String {
    // The line breaks of the structured lines of the unformatted gap, in order.
    let mut kept_breaks = structured_line_ends(original).into_iter().map(|(_, brk)| brk);
    let mut out = String::with_capacity(gap.len() + 4);
    let bytes = gap.as_bytes();
    let mut i = 0;
    while i < gap.len() {
        let at_line_start = gap[..i].trim_end_matches([' ', '\t']).is_empty()
            || gap[..i].trim_end_matches([' ', '\t']).ends_with(['\n', '\r']);
        if gap[i..].starts_with("/*") {
            let end = gap[i + 2..].find("*/").map_or(gap.len(), |p| i + 2 + p + 2);
            out.push_str(&gap[i..end]);
            i = end;
        } else if gap[i..].starts_with("//") || at_line_start && gap[i..].starts_with('#') {
            let mut end = gap[i..].find(['\r', '\n']).map_or(gap.len(), |p| i + p);
            out.push_str(&gap[i..end]);
            if is_doc_comment_line(&gap[i..]) || gap[i..].starts_with('#') {
                // Documentation comments and directives are structured trivia that the
                // formatter does not rewrite: their lines keep their line breaks.
                let len = line_break_len(&gap[end..]);
                out.push_str(kept_breaks.next().unwrap_or(&gap[end..end + len]));
                end += len;
            }
            i = end;
        } else if bytes[i] == b'\r' {
            i += if bytes.get(i + 1) == Some(&b'\n') { 2 } else { 1 };
            out.push_str(newline);
        } else if bytes[i] == b'\n' {
            i += 1;
            out.push_str(newline);
        } else {
            let c = gap[i..].chars().next().unwrap_or(' ');
            out.push(c);
            i += c.len_utf8();
        }
    }
    out
}

/// The documentation comment and directive lines of a gap (their start), with their line
/// breaks, in order.
fn structured_line_ends(gap: &str) -> Vec<(usize, &str)> {
    let mut found = Vec::new();
    let mut line_start = 0;
    while line_start < gap.len() {
        let line_end = gap[line_start..].find(['\r', '\n']).map_or(gap.len(), |q| line_start + q);
        let content = line_start + (gap[line_start..line_end].len() - gap[line_start..line_end].trim_start_matches([' ', '\t']).len());
        let rest = &gap[content..line_end];
        let structured = if rest.starts_with('#') {
            Some(content)
        } else {
            // A documentation comment may follow a block comment on its line: `/* */ ///`.
            gap[content..line_end]
                .match_indices("///")
                .find(|&(p, _)| is_doc_comment_line(&gap[content + p..]) && !gap[..content + p].ends_with('/'))
                .map(|(p, _)| content + p)
        };
        let brk = &gap[line_end..line_end + line_break_len(&gap[line_end..])];
        if let Some(at) = structured {
            found.push((at, brk));
        }
        line_start = line_end + brk.len().max(usize::from(line_end == gap.len()));
    }
    found
}

/// A gap without a line break (and without comments) becomes a line break followed by
/// `indentation`.
fn ensure_line_break(gap: &str, newline: &str, indentation: &str) -> String {
    if gap.contains(['\n', '\r']) || gap.contains("/*") || gap.contains("//") {
        return gap.to_string();
    }
    format!("{newline}{indentation}")
}

/// A gap whose first trivia after its line breaks is a documentation comment, or that holds
/// nothing but whitespace, gets at most `lines` line breaks there: the operation
/// `ElasticTriviaFormattingRule` makes of `LineBreaksAfterCloseBrace` is `ForceLines`, which
/// drops the blank lines beyond it. (Another comment or a directive keeps its lines.)
fn with_line_breaks(gap: String, lines: usize, newline: &str) -> String {
    let content = gap.find(|c: char| !c.is_whitespace()).unwrap_or(gap.len());
    let (lead, rest) = gap.split_at(content);
    let doc = is_doc_comment_line(rest) || rest.starts_with("/**") && !rest.starts_with("/**/");
    if !rest.is_empty() && !doc || lead.matches(newline).count() <= lines {
        return gap;
    }
    format!("{}{}{rest}", newline.repeat(lines), line_indentation(lead))
}

/// The indentation of the last line of `text`.
fn line_indentation(text: &str) -> &str {
    let start = text.rfind(['\n', '\r']).map_or(0, |p| p + 1);
    let line = &text[start..];
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// A gap that breaks the line once gets a second line break (a blank line) before its
/// trailing indentation.
fn ensure_blank_line(gap: &str, newline: &str) -> String {
    // The line breaks before the first trivia that is not whitespace.
    let content = gap.find(|c: char| !c.is_whitespace()).unwrap_or(gap.len());
    let lead = &gap[..content];
    let rest = &gap[content..];
    let breaks = lead.matches('\n').count() + lead.matches('\r').count() - lead.matches("\r\n").count();
    // A comment or directive keeps its lines, but a documentation comment (structured
    // trivia) gets the blank line before it.
    let doc = is_doc_comment_line(rest) || rest.starts_with("/**") && !rest.starts_with("/**/");
    if breaks != 1 || !rest.is_empty() && !doc {
        return gap.to_string();
    }
    let indent_start = lead.rfind(['\n', '\r']).map_or(0, |p| p + 1);
    let (head, tail) = gap.split_at(indent_start);
    format!("{head}{newline}{tail}")
}

/// `///` starts a single-line documentation comment (`////` is a regular comment).
fn is_doc_comment_line(text: &str) -> bool {
    text.starts_with("///") && !text.starts_with("////")
}

fn line_break_len(text: &str) -> usize {
    if text.starts_with("\r\n") {
        2
    } else if text.starts_with(['\r', '\n']) {
        1
    } else {
        0
    }
}
