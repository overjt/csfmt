//! Attribution of formatting changes to `dotnet format` diagnostic IDs, with positions in
//! the original source (used by `--report` and `--verify-no-changes` output).

use csfmt_syntax::TextRange;

use crate::TextEdit;
use crate::diff::compute_edits;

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
        let edits = compute_edits(before, after);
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
