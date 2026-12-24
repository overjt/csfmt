//! Attribution of formatting changes to `dotnet format` diagnostic IDs, with positions in
//! the original source (used by `--report` and `--verify-no-changes` output).

use csfmt_syntax::{SyntaxKind, TextRange};

use crate::TextEdit;
use crate::diff::{DiffOp, compute_edits, diff_lines, split_lines_with_offsets, trim_common_edges};

/// One change made by the formatter, located in the original source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatChange {
    /// Byte offset in the original source.
    pub offset: usize,
    /// `WHITESPACE`, `ENDOFLINE`, `FINALNEWLINE`, `CHARSET`, `IMPORTS`, or an `IDE....` id.
    pub diagnostic_id: String,
    /// Message in the style of `dotnet format` (e.g. `Fix whitespace formatting. Insert '\n'.`).
    pub description: String,
}

/// Records successive rewrites of a document and maps their edits back to the original.
#[derive(Debug, Default)]
pub(crate) struct ChangeTracker {
    /// Edits of each recorded step, in that step's input coordinates.
    batches: Vec<Vec<TextEdit>>,
    pub(crate) changes: Vec<FormatChange>,
}

impl ChangeTracker {
    /// Records a rewrite attributed to a style rule (or `IMPORTS`).
    pub(crate) fn record_rule(&mut self, before: &str, after: &str, id: &str, description: &str) {
        if before == after {
            return;
        }
        let edits = rule_edits(before, after);
        for edit in &edits {
            let offset = self.map_back(edit.range.start);
            self.changes.push(FormatChange {
                offset,
                diagnostic_id: id.to_string(),
                description: description.to_string(),
            });
        }
        self.batches.push(edits);
    }

    /// Records the whitespace passes (formatting, line endings, final newline, BOM).
    pub(crate) fn record_whitespace(&mut self, before: &str, after: &str) {
        if before == after {
            return;
        }
        let edits = compute_edits(before, after);
        let mut fine = Vec::new();
        for edit in &edits {
            split_whitespace_edit(before, edit, &mut fine);
        }
        let eof = before.len();
        for edit in &fine {
            let old = &before[edit.range.start..edit.range.end];
            let new = edit.replacement.as_str();
            let (id, prefix) = if edit.range.start == 0 && (old.starts_with('\u{feff}') || new.starts_with('\u{feff}')) {
                ("CHARSET", "Fix file encoding.")
            } else if edit.range.end == eof
                && is_line_breaks(old)
                && is_line_breaks(new)
                && (old.is_empty() || new.is_empty())
            {
                ("FINALNEWLINE", "Fix final newline.")
            } else if is_line_breaks(old)
                && is_line_breaks(new)
                && !old.is_empty()
                && line_break_count(old) == line_break_count(new)
            {
                ("ENDOFLINE", "Fix end of line marker.")
            } else {
                ("WHITESPACE", "Fix whitespace formatting.")
            };
            let action = if old.is_empty() {
                format!("Insert '{}'.", escape_whitespace(new))
            } else if new.is_empty() {
                format!("Delete {} characters.", old.chars().count())
            } else {
                format!(
                    "Replace {} characters with '{}'.",
                    old.chars().count(),
                    escape_whitespace(new)
                )
            };
            let offset = self.map_back(edit.range.start);
            self.changes.push(FormatChange {
                offset,
                diagnostic_id: id.to_string(),
                description: format!("{prefix} {action}"),
            });
        }
        self.batches.push(edits);
    }

    /// Maps an offset in the latest recorded text back to the original source.
    fn map_back(&self, mut offset: usize) -> usize {
        for batch in self.batches.iter().rev() {
            offset = map_through(offset, batch);
        }
        offset
    }

    pub(crate) fn into_changes(mut self) -> Vec<FormatChange> {
        self.changes.sort_by_key(|c| c.offset);
        self.changes
    }
}

/// The edits of a rule's rewrite, one per changed line where lines keep their content
/// (a rule that re-indents a block, like the file-scoped namespace fix, changes every line
/// of it): lines are aligned on their content without surrounding whitespace, so each fix
/// keeps its own position and the later rules map back through the rewrite line by line.
fn rule_edits(before: &str, after: &str) -> Vec<TextEdit> {
    let old_lines = split_lines_with_offsets(before);
    let new_lines = split_lines_with_offsets(after);
    let old_keys: Vec<&str> = old_lines.iter().map(|(_, l)| l.trim()).collect();
    let new_keys: Vec<&str> = new_lines.iter().map(|(_, l)| l.trim()).collect();
    let line_start = |lines: &[(usize, &str)], i: usize, len: usize| lines.get(i).map_or(len, |(o, _)| *o);
    let mut edits = Vec::new();
    let mut push = |old_range: (usize, usize), new_range: (usize, usize)| {
        let old = &before[old_range.0..old_range.1];
        let new = &after[new_range.0..new_range.1];
        if old == new {
            return;
        }
        let (start, old_end, new_end) = trim_common_edges(old, new);
        edits.push(TextEdit {
            range: TextRange::new(old_range.0 + start, old_range.0 + old_end),
            replacement: new[start..new_end].to_string(),
        });
    };
    let ops = diff_lines(&old_keys, &new_keys);
    let mut i = 0;
    while i < ops.len() {
        match ops[i] {
            DiffOp::Equal(oi, ni) => {
                let (o, ol) = old_lines[oi];
                let (n, nl) = new_lines[ni];
                push((o, o + ol.len()), (n, n + nl.len()));
                i += 1;
            }
            _ => {
                // A run of deleted and inserted lines: one edit per line when as many lines
                // are inserted as deleted (each line rewritten in place), else one edit.
                let mut deleted = Vec::new();
                let mut inserted = Vec::new();
                while i < ops.len() && !matches!(ops[i], DiffOp::Equal(..)) {
                    match ops[i] {
                        DiffOp::Delete(oi) => deleted.push(old_lines[oi]),
                        DiffOp::Insert(ni) => inserted.push(new_lines[ni]),
                        DiffOp::Equal(..) => {}
                    }
                    i += 1;
                }
                if deleted.len() == inserted.len() {
                    for (&(o, ol), &(n, nl)) in deleted.iter().zip(&inserted) {
                        push((o, o + ol.len()), (n, n + nl.len()));
                    }
                    continue;
                }
                let span = |lines: &[(usize, &str)]| {
                    lines.first().map(|(start, _)| {
                        let (last, text) = lines[lines.len() - 1];
                        (*start, last + text.len())
                    })
                };
                let (old_span, new_span) = (span(&deleted), span(&inserted));
                // Where the run sits in the other text: before the next equal line.
                let next = ops.get(i).and_then(|op| match op {
                    DiffOp::Equal(oi, ni) => Some((*oi, *ni)),
                    _ => None,
                });
                let old_at = next.map_or(before.len(), |(oi, _)| line_start(&old_lines, oi, before.len()));
                let new_at = next.map_or(after.len(), |(_, ni)| line_start(&new_lines, ni, after.len()));
                push(old_span.unwrap_or((old_at, old_at)), new_span.unwrap_or((new_at, new_at)));
            }
        }
    }
    edits
}

/// Maps `offset` in the output of `edits` back to their input.
fn map_through(offset: usize, edits: &[TextEdit]) -> usize {
    let mut delta: isize = 0;
    for edit in edits {
        let out_start = (edit.range.start as isize + delta) as usize;
        let out_end = out_start + edit.replacement.len();
        if offset < out_start {
            break;
        }
        if offset < out_end {
            return edit.range.start;
        }
        delta += edit.replacement.len() as isize - (edit.range.end - edit.range.start) as isize;
    }
    (offset as isize - delta).max(0) as usize
}

/// Minimal edits turning `original` into `formatted`: line hunks that only change
/// whitespace are split into one edit per changed whitespace run, so editors keep cursors,
/// selections and markers in place.
pub(crate) fn fine_grained_edits(original: &str, formatted: &str) -> Vec<TextEdit> {
    let mut out = Vec::new();
    for edit in compute_edits(original, formatted) {
        split_whitespace_edit(original, &edit, &mut out);
    }
    out
}

/// The text changes `dotnet format whitespace --verify-no-changes` reports for a rewrite
/// that only changes whitespace. Roslyn's formatter rewrites the trivia between two tokens
/// as a whole: when any of it changes, it gives one change per whitespace piece of it
/// (between the tokens, comments and directives), unchanged pieces included. Each change
/// keeps only what follows the prefix it shares with the old text (`TextChange.SimpleDiff`),
/// and a piece left as it was is reported whole. Each change is `(offset in before, old
/// text, new text)`.
pub fn whitespace_text_changes(before: &str, after: &str) -> Vec<(usize, String, String)> {
    let old_tokens = csfmt_syntax::tokenize(before);
    let new_tokens = csfmt_syntax::tokenize(after);
    let same_tokens = old_tokens.len() == new_tokens.len()
        && old_tokens.iter().zip(&new_tokens).all(|(a, b)| a.kind == b.kind && a.text == b.text);
    if !same_tokens {
        return simple_diffs(whitespace_pieces(before, (0, before.len()), after, (0, after.len()))
            .unwrap_or_else(|| {
                fine_grained_edits(before, after)
                    .into_iter()
                    .map(|edit| (edit.range.start, before[edit.range.start..edit.range.end].to_string(), edit.replacement))
                    .collect()
            }));
    }
    // The comments, directives and other non-whitespace trivia of a region.
    let delimiters = |text: &str, previous: Option<&csfmt_syntax::SyntaxToken>, token: &csfmt_syntax::SyntaxToken| {
        previous
            .into_iter()
            .flat_map(|p| p.trailing_trivia.iter())
            .chain(&token.leading_trivia)
            .filter(|t| !matches!(t.kind, SyntaxKind::Whitespace | SyntaxKind::EndOfLine))
            .map(|t| (t.range.start, t.range.end))
            .filter(|(start, end)| text[*start..*end].chars().any(|c| !is_ws(c)))
            .collect::<Vec<_>>()
    };
    let mut changes = Vec::new();
    let (mut old_end, mut new_end) = (0, 0);
    for (i, (old, new)) in old_tokens.iter().zip(&new_tokens).enumerate() {
        let old_region = (old_end, old.range.start.max(old_end));
        let new_region = (new_end, new.range.start.max(new_end));
        (old_end, new_end) = (old.range.end, new.range.end);
        if before[old_region.0..old_region.1] == after[new_region.0..new_region.1] {
            continue;
        }
        let old_delimiters = delimiters(before, i.checked_sub(1).map(|p| &old_tokens[p]), old);
        let new_delimiters = delimiters(after, i.checked_sub(1).map(|p| &new_tokens[p]), new);
        match trivia_pieces(before, old_region, &old_delimiters, after, new_region, &new_delimiters) {
            Some(pieces) => changes.extend(pieces),
            None => changes.push((
                old_region.0,
                before[old_region.0..old_region.1].to_string(),
                after[new_region.0..new_region.1].to_string(),
            )),
        }
    }
    simple_diffs(changes)
}

/// The whitespace pieces of the trivia between two tokens in `before` and in `after` (the
/// gaps around its comments and directives), paired, all of them. `None` when the trivia
/// differ in more than whitespace.
fn trivia_pieces(
    before: &str,
    old_region: (usize, usize),
    old_delimiters: &[(usize, usize)],
    after: &str,
    new_region: (usize, usize),
    new_delimiters: &[(usize, usize)],
) -> Option<Vec<(usize, String, String)>> {
    let same = old_delimiters.len() == new_delimiters.len()
        && old_delimiters
            .iter()
            .zip(new_delimiters)
            .all(|(a, b)| before[a.0..a.1] == after[b.0..b.1]);
    if !same {
        return None;
    }
    let gaps = |(start, end): (usize, usize), delimiters: &[(usize, usize)]| {
        let mut out = Vec::new();
        let mut at = start;
        for &(s, e) in delimiters {
            out.push((at, s.max(at)));
            at = e;
        }
        out.push((at, end.max(at)));
        out
    };
    Some(
        gaps(old_region, old_delimiters)
            .into_iter()
            .zip(gaps(new_region, new_delimiters))
            .filter(|(o, n)| o.0 < o.1 || n.0 < n.1)
            .map(|(o, n)| (o.0, before[o.0..o.1].to_string(), after[n.0..n.1].to_string()))
            .collect(),
    )
}

/// The changed whitespace pieces of a region of `before` and of `after` (between the same
/// non-whitespace characters), paired. `None` when the regions differ in more than
/// whitespace.
fn whitespace_pieces(
    before: &str,
    old_region: (usize, usize),
    after: &str,
    new_region: (usize, usize),
) -> Option<Vec<(usize, String, String)>> {
    let pieces = |text: &str, (start, end): (usize, usize)| {
        let mut out = Vec::new();
        let mut piece_start = start;
        for (i, c) in text[start..end].char_indices() {
            if !is_ws(c) {
                out.push((piece_start, start + i, c));
                piece_start = start + i + c.len_utf8();
            }
        }
        out.push((piece_start, end, '\0'));
        out
    };
    let (old_pieces, new_pieces) = (pieces(before, old_region), pieces(after, new_region));
    if old_pieces.len() != new_pieces.len() || old_pieces.iter().zip(&new_pieces).any(|(a, b)| a.2 != b.2) {
        return None;
    }
    Some(
        old_pieces
            .iter()
            .zip(&new_pieces)
            .filter_map(|(&(os, oe, _), &(ns, ne, _))| {
                let (old, new) = (&before[os..oe], &after[ns..ne]);
                (old != new).then(|| (os, old.to_string(), new.to_string()))
            })
            .collect(),
    )
}

/// `TextChange.SimpleDiff`: drops the prefix a change's new text shares with the old one,
/// unless the texts are the same.
fn simple_diffs(changes: Vec<(usize, String, String)>) -> Vec<(usize, String, String)> {
    changes
        .into_iter()
        .map(|(start, old, new)| {
            if old == new {
                return (start, old, new);
            }
            let common = old
                .char_indices()
                .zip(new.chars())
                .find(|((_, a), b)| a != b)
                .map_or_else(|| old.len().min(new.len()), |((i, _), _)| i);
            (start + common, old[common..].to_string(), new[common..].to_string())
        })
        .collect()
}

/// Splits a hunk that only changes whitespace into one edit per changed whitespace run
/// (like the per-token changes `dotnet format` reports). Other hunks are kept whole.
fn split_whitespace_edit(source: &str, edit: &TextEdit, out: &mut Vec<TextEdit>) {
    let old = &source[edit.range.start..edit.range.end];
    let new = edit.replacement.as_str();
    let strip = |s: &str| s.chars().filter(|c| !is_ws(*c)).collect::<String>();
    if strip(old) != strip(new) {
        out.push(edit.clone());
        return;
    }
    let runs_old = whitespace_runs(old);
    let runs_new = whitespace_runs(new);
    if runs_old.len() != runs_new.len() {
        out.push(edit.clone());
        return;
    }
    for ((os, oe), (ns, ne)) in runs_old.into_iter().zip(runs_new) {
        if old[os..oe] != new[ns..ne] {
            out.push(TextEdit {
                range: TextRange::new(edit.range.start + os, edit.range.start + oe),
                replacement: new[ns..ne].to_string(),
            });
        }
    }
}

/// Byte ranges of the whitespace runs between non-whitespace characters, including the
/// (possibly empty) runs before the first and after the last one.
fn whitespace_runs(s: &str) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    let mut start = 0;
    let mut in_ws = true;
    for (i, c) in s.char_indices() {
        if is_ws(c) {
            if !in_ws {
                start = i;
                in_ws = true;
            }
        } else if in_ws {
            runs.push((start, i));
            in_ws = false;
        } else {
            // Adjacent non-whitespace characters: an empty run between them.
            runs.push((i, i));
        }
    }
    if in_ws {
        runs.push((start, s.len()));
    } else {
        runs.push((s.len(), s.len()));
    }
    runs
}

fn is_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n' | '\u{feff}' | '\u{0b}' | '\u{0c}')
}

fn is_line_breaks(s: &str) -> bool {
    s.chars().all(|c| c == '\r' || c == '\n')
}

fn line_break_count(s: &str) -> usize {
    s.matches('\n').count() + s.matches('\r').count() - s.matches("\r\n").count()
}

fn escape_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for c in s.chars() {
        match c {
            ' ' => out.push_str("\\s"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitespace_text_changes_span_token_gaps_like_roslyn_simple_diff() {
        // `dotnet format whitespace --verify-no-changes` (SDK 10.0.401) reports for this file:
        // (3,12) Replace 3 characters with '\n\s\s\s\s'; (4,3) Insert '\s\s\s\s\s\s';
        // (4,11) Delete 2 characters.
        let before = "namespace N\n{\n    class C   {\n  int M()   { return 1; }\n    }\n}\n";
        let after = "namespace N\n{\n    class C\n    {\n        int M() { return 1; }\n    }\n}\n";
        let changes = whitespace_text_changes(before, after);
        let at = |offset: usize| {
            let line = before[..offset].matches('\n').count() + 1;
            let col = offset - before[..offset].rfind('\n').map_or(0, |n| n + 1) + 1;
            (line, col)
        };
        let got: Vec<_> = changes
            .iter()
            .map(|(offset, old, new)| (at(*offset), old.as_str(), new.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                ((3, 12), "   ", "\n    "),
                ((4, 3), "", "      "),
                ((4, 11), "  ", ""),
            ]
        );
    }

    #[test]
    fn whitespace_text_changes_report_every_piece_of_changed_trivia() {
        // Respawn's MySqlTests.cs (lines 46-56): only the blank line 49 has trailing
        // whitespace, yet dotnet format whitespace --verify-no-changes (SDK 10.0.401)
        // reports every whitespace piece between `;` and `db`: (46,64) Replace 14 characters
        // with '\n\n\s*12'; (49,1) Replace 25 characters with '\n\s*12'; (50,58),
        // (51,50) Replace 13 characters; (52,50), (54,70) Replace 14 characters.
        let pad = " ".repeat(12);
        let body = |blank: &str| {
            format!(
                "class C\n{{\n    void M()\n    {{\n{pad}using var db = await fixture.CreateDatabaseAsync();\n\n{pad}// Tests a more complex scenario with 2 FK relationships\n{blank}\n{pad}// - Foo has both a PK and an FK relationship\n{pad}// - Bob.BobValue PK --> Foo.BobValue\n{pad}// - Foo.FooValue PK --> Bar.BarValue\n\n{pad}// It should delete the tables in the order Bar, Foo, Bob\n\n{pad}db.Execute(\"x\");\n    }}\n}}\n"
            )
        };
        let (before, after) = (body(&pad), body(""));
        let index = csfmt_syntax::LineIndex::new(&before);
        let got: Vec<_> = whitespace_text_changes(&before, &after)
            .iter()
            .map(|(offset, old, new)| {
                let (line, col) = index.line_col_one_based(*offset);
                (line, col, old.chars().count(), new.clone())
            })
            .collect();
        let indent = |n: usize| format!("{}{pad}", "\n".repeat(n));
        assert_eq!(
            got,
            vec![
                (5, 64, 14, indent(2)),
                (8, 1, 25, indent(1)),
                (9, 58, 13, indent(1)),
                (10, 50, 13, indent(1)),
                (11, 50, 14, indent(2)),
                (13, 70, 14, indent(2)),
            ]
        );
    }

    #[test]
    fn whitespace_changes_are_split_and_classified_like_dotnet_format() {
        let before = "class C{\r\n  void M(){ }\r\n}";
        let after = "class C\n{\n    void M() { }\n}\n";
        let mut tracker = ChangeTracker::default();
        tracker.record_whitespace(before, after);
        let changes = tracker.into_changes();
        let ids: Vec<&str> = changes.iter().map(|c| c.diagnostic_id.as_str()).collect();
        assert!(ids.contains(&"WHITESPACE"), "{changes:?}");
        assert!(ids.contains(&"ENDOFLINE"), "{changes:?}");
        assert!(ids.contains(&"FINALNEWLINE"), "{changes:?}");
        let first = &changes[0];
        assert_eq!(first.offset, 7);
        assert_eq!(first.description, "Fix whitespace formatting. Insert '\\n'.");
    }

    #[test]
    fn rule_changes_map_back_to_original_offsets() {
        let original = "class C { void M() { if (a) b(); } }";
        let step1 = "class C { void M() { if (a) { b(); } } }";
        let mut tracker = ChangeTracker::default();
        tracker.record_rule(original, step1, "IDE0011", "Add braces.");
        let step2 = "class C\n{ void M() { if (a) { b(); } } }";
        tracker.record_whitespace(step1, step2);
        let changes = tracker.into_changes();
        assert_eq!(changes[0].offset, 7);
        assert_eq!(changes[0].diagnostic_id, "WHITESPACE");
        let braces = changes.iter().find(|c| c.diagnostic_id == "IDE0011").unwrap();
        assert_eq!(&original[braces.offset..braces.offset + 1], "b");
    }
}
