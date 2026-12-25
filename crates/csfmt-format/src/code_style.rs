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
use crate::diff::{DiffOp, diff_lines};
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
    let after_fix = |before: &str, after: &str| format_around_edits(before, after, options);
    style::apply_style_rules(body, options, tracker, &after_fix)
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

/// Formats the whitespace around the edits that turned `before` into `after`, like the
/// cleanup of a Roslyn code fix: the tokens a fix creates carry elastic trivia, and only
/// the gaps between tokens (whitespace and comments) next to such a token, or where tokens
/// were removed, are formatted. Every other gap keeps its text.
///
/// A formatted gap takes the whitespace formatter's result, written with Roslyn's newline
/// ([`fallback_newline`]); after a new `}` that ends a line, `ElasticTriviaFormattingRule`
/// adds a blank line before what follows (`LineBreaksAfterCloseBrace`), unless that is
/// `}`, `else`, `catch`, `finally`, the `while` of a `do` or the end of the file.
///
/// Falls back to `after` when the token sequences cannot be aligned.
pub(crate) fn format_around_edits(before: &str, after: &str, options: &FormatOptions) -> String {
    format_around_edits_with(before, after, options, &[])
}

/// [`format_around_edits`], also formatting the nodes of `after` at the byte ranges in
/// `formatted_nodes` (nodes a fix annotates with `Formatter.Annotation`): the gap before
/// each of their tokens.
pub(crate) fn format_around_edits_with(
    before: &str,
    after: &str,
    options: &FormatOptions,
    formatted_nodes: &[(usize, usize)],
) -> String {
    format_around_edits_impl(before, after, options, formatted_nodes, &[])
}

/// [`format_around_edits_with`], but the gaps before the tokens of `after` that start in
/// one of the `pinned` byte ranges keep the line breaks and comments the fix wrote (it lays
/// them out as the cleanup does), with the formatter's indentation.
pub(crate) fn format_around_edits_pinned(
    before: &str,
    after: &str,
    options: &FormatOptions,
    formatted_nodes: &[(usize, usize)],
    pinned: &[(usize, usize)],
) -> String {
    format_around_edits_impl(before, after, options, formatted_nodes, pinned)
}

fn format_around_edits_impl(
    before: &str,
    after: &str,
    options: &FormatOptions,
    formatted_nodes: &[(usize, usize)],
    pinned: &[(usize, usize)],
) -> String {
    if before == after {
        return after.to_string();
    }
    let Some(before_tokens) = tokens_and_gaps(before, options) else {
        return after.to_string();
    };
    let Some(after_tokens) = tokens_and_gaps(after, options) else {
        return after.to_string();
    };
    let n = after_tokens.tokens.len();

    // Token-level diff: which tokens of `after` are new, and where tokens were removed.
    let key = |t: &(SyntaxKind, String)| format!("{:?}\u{0}{}", t.0, t.1);
    let old_keys: Vec<String> = before_tokens.tokens.iter().map(key).collect();
    let new_keys: Vec<String> = after_tokens.tokens.iter().map(key).collect();
    let old_refs: Vec<&str> = old_keys.iter().map(String::as_str).collect();
    let new_refs: Vec<&str> = new_keys.iter().map(String::as_str).collect();
    // `matched[k]`: the token of `before` that token `k` of `after` is, if it is not new.
    let mut matched: Vec<Option<usize>> = vec![None; n];
    for op in diff_lines(&old_refs, &new_refs) {
        if let DiffOp::Equal(oi, ni) = op {
            matched[ni] = Some(oi);
        }
    }
    // A run of new tokens can slide over an equal token (`; } }` against `; }`: which `}`
    // is new?). Keep the alignment where the kept token's whitespace did not change.
    let gap_eq = |o: usize, a: usize| {
        u8::from(before_tokens.gap_text(before, o) == after_tokens.gap_text(after, a))
    };
    // Ties go to the token whose line has the same indentation (a new `}` closing a body
    // the fix added sits deeper than the kept `}` of its container).
    let indent_eq = |o: usize, a: usize| {
        let last_line = |gap: &str| gap.rsplit(['\n', '\r']).next().unwrap_or("").to_string();
        let (b, f) = (before_tokens.gap_text(before, o), after_tokens.gap_text(after, a));
        u8::from(b.contains('\n') == f.contains('\n') && last_line(b) == last_line(f))
    };
    let score = |a: usize, o: usize| 2 * (gap_eq(o, a) + gap_eq(o + 1, a + 1)) + indent_eq(o, a);
    let mut i = 0;
    while i < n {
        if matched[i].is_some() {
            i += 1;
            continue;
        }
        let (mut s, mut e) = (i, i);
        while e < n && matched[e].is_none() {
            e += 1;
        }
        while s > 0 && new_keys[s - 1] == new_keys[e - 1] {
            let Some(o) = matched[s - 1] else { break };
            if score(e - 1, o) <= score(s - 1, o) {
                break;
            }
            matched[e - 1] = Some(o);
            matched[s - 1] = None;
            s -= 1;
            e -= 1;
        }
        while e < n && new_keys[s] == new_keys[e] {
            let Some(o) = matched[e] else { break };
            if score(s, o) <= score(e, o) {
                break;
            }
            matched[s] = Some(o);
            matched[e] = None;
            s += 1;
            e += 1;
        }
        i = e.max(i + 1);
    }

    let is_new: Vec<bool> = matched.iter().map(Option::is_none).collect();
    // `touched[k]`: gap `k` (before token `k`; `n` = after the last token) is formatted:
    // next to a new token, where tokens were removed, or changed by the fix.
    let mut touched = vec![false; n + 1];
    let mut prev_old: Option<usize> = None;
    for k in 0..n {
        match matched[k] {
            None => {
                touched[k] = true;
                touched[k + 1] = true;
            }
            Some(o) => {
                let removed = match (k, prev_old) {
                    (0, _) => o > 0,
                    (_, Some(p)) => !is_new[k - 1] && o != p + 1,
                    (_, None) => false,
                };
                if removed || before_tokens.gap_text(before, o) != after_tokens.gap_text(after, k) {
                    touched[k] = true;
                }
                prev_old = Some(o);
            }
        }
    }
    for (k, &(start, _)) in after_tokens.ranges.iter().enumerate() {
        if formatted_nodes.iter().any(|&(s, e)| s <= start && start < e) {
            touched[k] = true;
        }
    }
    let old_n = before_tokens.tokens.len();
    if prev_old.map_or(old_n > 0, |p| p + 1 != old_n)
        || before_tokens.gap_text(before, old_n) != after_tokens.gap_text(after, n)
    {
        touched[n] = true;
    }
    if !touched.iter().any(|&t| t) {
        return after.to_string();
    }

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
    for k in 0..=n {
        let a_text = after_tokens.gap_text(after, k);
        let token_start = after_tokens.ranges.get(k).map_or(after.len(), |r| r.0);
        if pinned.iter().any(|&(s, e)| s <= token_start && token_start < e) {
            // The fix's lines, with the indentation the formatter gives the token and the
            // comments before it.
            out.push_str(&with_formatted_indentation(a_text, formatted_tokens.gap_text(&formatted, k)));
        } else if touched[k] {
            let f_text = formatted_tokens.gap_text(&formatted, k);
            // A modifier a fix inserts first (IDE0040, IDE0036) takes over the leading trivia
            // of the declaration's first token: that gap is original trivia, not elastic, and
            // keeps its text unless formatting changes it.
            let carried = k < n
                && is_new[k]
                && !(k > 0 && is_new[k - 1])
                && is_modifier(&after_tokens.tokens[k].1)
                && matched
                    .get(k + 1)
                    .copied()
                    .flatten()
                    .is_some_and(|o| before_tokens.gap_text(before, o) == a_text);
            let elastic = !carried && ((k > 0 && is_new[k - 1]) || (k < n && is_new[k]));
            let mut gap = if elastic || normalize_line_endings(f_text, "\n") != normalize_line_endings(a_text, "\n") {
                rewrite_newlines(f_text, newline, a_text)
            } else {
                a_text.to_string()
            };
            if k > 0 && is_new[k - 1] && after_tokens.tokens[k - 1].1 == "}" {
                let next = after_tokens.tokens.get(k).map(|t| t.1.as_str());
                let next_is_do_while = next == Some("while") && closes_do_body(&after_tokens, k - 1);
                if next_is_do_while {
                    // `LineBreaksAfterCloseBrace`: one line break before the `while` of a
                    // `do` (no user option covers it).
                    gap = ensure_line_break(&gap, newline, line_indentation(&out));
                } else if !matches!(next, None | Some("}" | "else" | "catch" | "finally")) {
                    gap = ensure_blank_line(&gap, newline);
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
/// `Formatter.Annotation` (`formatted_nodes`, byte ranges of `marked`) and the tokens with
/// elastic trivia (`SyntaxAnnotation.ElasticAnnotation`). Formatting a token formats the
/// gaps on both of its sides (the span from the previous token to the next one); a gap
/// with elastic trivia takes the formatter's whitespace, and any other formatted gap keeps
/// its text unless formatting changes it. Every other gap keeps its text.
///
/// A formatted gap is written with Roslyn's newline ([`fallback_newline`]); after a `}`
/// with elastic trailing trivia that ends a line, `ElasticTriviaFormattingRule` adds a blank
/// line before what follows (`LineBreaksAfterCloseBrace`), unless that is `}`, `else`,
/// `catch`, `finally`, the `while` of a `do` or the end of the file.
///
/// The gaps before the tokens that start in one of the `pinned` ranges (of `marked`) keep the
/// line breaks and comments the fix wrote (it lays them out as the cleanup does), with the
/// formatter's indentation.
pub(crate) fn format_fix(
    marked: &str,
    options: &FormatOptions,
    formatted_nodes: &[(usize, usize)],
    pinned: &[(usize, usize)],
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
    let pinned: Vec<(usize, usize)> = pinned.iter().map(|&(s, e)| (unmark(s), unmark(e))).collect();

    let Some(tokens) = tokens_and_gaps(&after, options) else {
        return after;
    };
    let n = tokens.tokens.len();
    // `touched[k]`: gap `k` (before token `k`; `n` = after the last token) is formatted;
    // `elastic[k]`: it holds elastic trivia; `trailing[k]`: the previous token's.
    let mut touched = vec![false; n + 1];
    let mut elastic = vec![false; n + 1];
    let mut trailing = vec![false; n + 1];
    for &(pos, leading) in &marks {
        let k = tokens.ranges.partition_point(|r| r.1 <= pos);
        elastic[k] = true;
        // The token that carries the mark: its gaps on both sides are formatted.
        let token = if leading { k } else { k.wrapping_sub(1) };
        if token < n {
            touched[token] = true;
            touched[token + 1] = true;
        }
        if !leading {
            trailing[k] = true;
        }
    }
    for (k, &(start, _)) in tokens.ranges.iter().enumerate() {
        if formatted_nodes.iter().any(|&(s, e)| s <= start && start < e) {
            touched[k] = true;
        }
    }
    if !touched.iter().any(|&t| t) {
        return after;
    }
    write_formatted_gaps(&after, &tokens, options, &touched, &elastic, &trailing, &pinned)
}

/// `after` with the gaps `touched` formatted ([`format_fix`]).
fn write_formatted_gaps(
    after: &str,
    after_tokens: &TokensAndGaps,
    options: &FormatOptions,
    touched: &[bool],
    elastic: &[bool],
    trailing: &[bool],
    pinned: &[(usize, usize)],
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
    for k in 0..=n {
        let a_text = after_tokens.gap_text(after, k);
        let token_start = after_tokens.ranges.get(k).map_or(after.len(), |r| r.0);
        if pinned.iter().any(|&(s, e)| s <= token_start && token_start < e) {
            // The fix's lines, with the indentation the formatter gives the token and the
            // comments before it.
            out.push_str(&with_formatted_indentation(a_text, formatted_tokens.gap_text(&formatted, k)));
        } else if touched[k] {
            let f_text = formatted_tokens.gap_text(&formatted, k);
            let mut gap = if elastic[k] || normalize_line_endings(f_text, "\n") != normalize_line_endings(a_text, "\n") {
                rewrite_newlines(f_text, newline, a_text)
            } else {
                a_text.to_string()
            };
            if k > 0 && trailing[k] && after_tokens.tokens[k - 1].1 == "}" {
                let next = after_tokens.tokens.get(k).map(|t| t.1.as_str());
                let next_is_do_while = next == Some("while") && closes_do_body(after_tokens, k - 1);
                if next_is_do_while {
                    // `LineBreaksAfterCloseBrace`: one line break before the `while` of a
                    // `do` (no user option covers it).
                    gap = ensure_line_break(&gap, newline, line_indentation(&out));
                } else if !matches!(next, None | Some("}" | "else" | "catch" | "finally")) {
                    gap = ensure_blank_line(&gap, newline);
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
    let tabs = options.indent_style == csfmt_config::IndentStyle::Tab;
    let mut out = String::with_capacity(text.len() + 64);
    for (k, &touched) in touched.iter().enumerate() {
        let a_text = tokens.gap_text(text, k);
        let f_text = formatted_tokens.gap_text(&formatted, k);
        // A gap with comments or directives that ends a line is always rebuilt when the file
        // indents with tabs (`ComplexTrivia.ShouldFormat`): its line breaks are rewritten.
        let complex_on_tabs = tabs
            && a_text.contains(['\n', '\r'])
            && (a_text.contains("//") || a_text.contains("/*") || a_text.contains('#'));
        if touched
            && (complex_on_tabs || normalize_line_endings(f_text, "\n") != normalize_line_endings(a_text, "\n"))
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
}

impl TokensAndGaps {
    /// Gap `k`: the text before token `k` (after the previous one); `k == len` is the text
    /// after the last token.
    fn gap_text<'a>(&self, text: &'a str, k: usize) -> &'a str {
        let start = if k == 0 { 0 } else { self.ranges[k - 1].1 };
        let end = self.ranges.get(k).map_or(text.len(), |r| r.0);
        &text[start..end]
    }
}

fn is_modifier(token: &str) -> bool {
    matches!(
        token,
        "public" | "private" | "protected" | "internal" | "file" | "static" | "extern" | "new"
            | "virtual" | "abstract" | "sealed" | "override" | "readonly" | "unsafe" | "required"
            | "volatile" | "async" | "partial" | "const"
    )
}

/// The tokens of `text` (without the end-of-file token) and their ranges.
fn tokens_and_gaps(text: &str, options: &FormatOptions) -> Option<TokensAndGaps> {
    let parse = parse_source(text, options);
    let mut tokens = Vec::new();
    let mut ranges = Vec::new();
    let mut parents = Vec::new();
    collect_tokens(parse.syntax(), SyntaxKind::CompilationUnit, &mut tokens, &mut ranges, &mut parents);
    Some(TokensAndGaps { tokens, ranges, parents })
}

fn collect_tokens(
    node: &csfmt_syntax::SyntaxNode,
    parent: SyntaxKind,
    tokens: &mut Vec<(SyntaxKind, String)>,
    ranges: &mut Vec<(usize, usize)>,
    parents: &mut Vec<SyntaxKind>,
) {
    for child in node.children() {
        if let Some(n) = child.as_node() {
            collect_tokens(n, node.kind(), tokens, ranges, parents);
        } else if let Some(t) = child.as_token() {
            if t.kind == SyntaxKind::Eof || t.range.start == t.range.end {
                continue;
            }
            tokens.push((t.kind, t.text.clone()));
            ranges.push((t.range.start, t.range.end));
            // A block's `}`: record the block's parent (`DoStatement` for `do { } while`).
            parents.push(if node.kind() == SyntaxKind::Block { parent } else { node.kind() });
        }
    }
}

/// The `}` at `index` closes the body of a `do` statement.
fn closes_do_body(tokens: &TokensAndGaps, index: usize) -> bool {
    tokens.parents.get(index) == Some(&SyntaxKind::DoStatement)
}

/// Writes every line break of `gap` outside comments with `newline`, but those of the
/// documentation comment lines, which keep their `original` line breaks.
fn rewrite_newlines(gap: &str, newline: &str, original: &str) -> String {
    // The line breaks of the documentation comment lines of the unformatted gap, in order.
    let mut doc_breaks = original
        .match_indices("///")
        .filter(|&(p, _)| is_doc_comment_line(&original[p..]) && !original[..p].ends_with('/'))
        .map(|(p, _)| {
            let end = original[p..].find(['\r', '\n']).map_or(original.len(), |q| p + q);
            &original[end..end + line_break_len(&original[end..])]
        });
    let mut out = String::with_capacity(gap.len() + 4);
    let bytes = gap.as_bytes();
    let mut i = 0;
    while i < gap.len() {
        if gap[i..].starts_with("/*") {
            let end = gap[i + 2..].find("*/").map_or(gap.len(), |p| i + 2 + p + 2);
            out.push_str(&gap[i..end]);
            i = end;
        } else if gap[i..].starts_with("//") {
            let mut end = gap[i..].find(['\r', '\n']).map_or(gap.len(), |p| i + p);
            out.push_str(&gap[i..end]);
            if is_doc_comment_line(&gap[i..]) {
                // A documentation comment is structured trivia that the formatter does not
                // rewrite: its lines keep their line breaks.
                let len = line_break_len(&gap[end..]);
                out.push_str(doc_breaks.next().unwrap_or(&gap[end..end + len]));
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

/// A gap without a line break (and without comments) becomes a line break followed by
/// `indentation`.
fn ensure_line_break(gap: &str, newline: &str, indentation: &str) -> String {
    if gap.contains(['\n', '\r']) || gap.contains("/*") || gap.contains("//") {
        return gap.to_string();
    }
    format!("{newline}{indentation}")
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
