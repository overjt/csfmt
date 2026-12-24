//! Unified diff generator and minimal `TextEdit` computation (pure Rust, zero deps).

use csfmt_syntax::TextRange;

use crate::TextEdit;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiffOp {
    Equal(usize, usize),
    Delete(usize),
    Insert(usize),
}

/// Splits `text` into line slices including each line's trailing EOL sequence,
/// along with the byte start offset of each line.
pub(crate) fn split_lines_with_offsets(text: &str) -> Vec<(usize, &str)> {
    let mut lines = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            i += if bytes.get(i + 1) == Some(&b'\n') {
                2
            } else {
                1
            };
            lines.push((start, &text[start..i]));
            start = i;
        } else if bytes[i] == b'\n' {
            i += 1;
            lines.push((start, &text[start..i]));
            start = i;
        } else {
            i += 1;
        }
    }
    if start < bytes.len() {
        lines.push((start, &text[start..]));
    }
    lines
}

/// Computes a line-level edit script between `old` and `new` using prefix/suffix trimming
/// plus Myers O(ND) diff (falling back to a single replacement hunk for huge diffs).
pub(crate) fn diff_lines(old: &[&str], new: &[&str]) -> Vec<DiffOp> {
    let mut prefix = 0;
    while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
        prefix += 1;
    }

    let mut suffix = 0;
    while suffix < (old.len() - prefix)
        && suffix < (new.len() - prefix)
        && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let old_mid = &old[prefix..old.len() - suffix];
    let new_mid = &new[prefix..new.len() - suffix];

    let mut ops = Vec::with_capacity(old.len().max(new.len()) + 8);
    for i in 0..prefix {
        ops.push(DiffOp::Equal(i, i));
    }

    if !old_mid.is_empty() || !new_mid.is_empty() {
        if let Some(mid_ops) = myers_diff(old_mid, new_mid, prefix, prefix) {
            ops.extend(mid_ops);
        } else if old_mid.len() == new_mid.len() {
            // Fast O(N) line-by-line diff when Myers exceeds MAX_D on equal-length files
            // (e.g. reindenting thousands of lines in a huge file).
            for i in 0..old_mid.len() {
                if old_mid[i] == new_mid[i] {
                    ops.push(DiffOp::Equal(prefix + i, prefix + i));
                } else {
                    ops.push(DiffOp::Delete(prefix + i));
                    ops.push(DiffOp::Insert(prefix + i));
                }
            }
        } else {
            for i in 0..old_mid.len() {
                ops.push(DiffOp::Delete(prefix + i));
            }
            for j in 0..new_mid.len() {
                ops.push(DiffOp::Insert(prefix + j));
            }
        }
    }

    let old_tail = old.len() - suffix;
    let new_tail = new.len() - suffix;
    for k in 0..suffix {
        ops.push(DiffOp::Equal(old_tail + k, new_tail + k));
    }

    ops
}

fn myers_diff(
    old: &[&str],
    new: &[&str],
    old_offset: usize,
    new_offset: usize,
) -> Option<Vec<DiffOp>> {
    const MAX_D: usize = 512;
    let n = old.len() as isize;
    let m = new.len() as isize;
    let max = ((n + m) as usize).min(MAX_D);
    let v_offset = max as isize;
    let v_len = 2 * max + 1;

    let mut v = vec![0isize; v_len];
    // Flat compact trace: step `d` stores `2*d + 1` elements for `k in -d..=d`
    // starting at offset `d * d`. Total memory <= (MAX_D + 1)^2 * 8 (~2 MiB max).
    let mut trace: Vec<isize> = Vec::new();

    let mut found_d = None;
    'outer: for d in 0..=max {
        let start = (v_offset - d as isize) as usize;
        let end = (v_offset + d as isize) as usize;
        trace.extend_from_slice(&v[start..=end]);

        let d_i = d as isize;
        let mut k = -d_i;
        while k <= d_i {
            let idx = (k + v_offset) as usize;
            let mut x = if k == -d_i || (k != d_i && v[idx - 1] < v[idx + 1]) {
                v[idx + 1]
            } else {
                v[idx - 1] + 1
            };
            let mut y = x - k;
            while x < n && y < m && old[x as usize] == new[y as usize] {
                x += 1;
                y += 1;
            }
            v[idx] = x;
            if x >= n && y >= m {
                found_d = Some(d);
                break 'outer;
            }
            k += 2;
        }
    }

    let d_final = found_d?;
    let mut ops = Vec::new();
    let mut x = n;
    let mut y = m;

    for d in (0..=d_final).rev() {
        if d == 0 {
            while x > 0 && y > 0 {
                x -= 1;
                y -= 1;
                ops.push(DiffOp::Equal(
                    old_offset + x as usize,
                    new_offset + y as usize,
                ));
            }
            break;
        }
        let d_i = d as isize;
        let base = d * d;
        let v_prev = &trace[base..base + 2 * d + 1];
        let k = x - y;
        let prev_k = if k == -d_i
            || (k != d_i && v_prev[(k - 1 + d_i) as usize] < v_prev[(k + 1 + d_i) as usize])
        {
            k + 1
        } else {
            k - 1
        };

        let prev_x = v_prev[(prev_k + d_i) as usize];
        let prev_y = prev_x - prev_k;

        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            ops.push(DiffOp::Equal(
                old_offset + x as usize,
                new_offset + y as usize,
            ));
        }

        if x == prev_x {
            y -= 1;
            ops.push(DiffOp::Insert(new_offset + y as usize));
        } else {
            x -= 1;
            ops.push(DiffOp::Delete(old_offset + x as usize));
        }
    }

    ops.reverse();
    Some(ops)
}

/// Computes minimal, non-overlapping `TextEdit`s transforming `original` into `formatted`.
pub(crate) fn compute_edits(original: &str, formatted: &str) -> Vec<TextEdit> {
    if original == formatted {
        return Vec::new();
    }

    let old_lines = split_lines_with_offsets(original);
    let new_lines = split_lines_with_offsets(formatted);
    let old_strs: Vec<&str> = old_lines.iter().map(|(_, s)| *s).collect();
    let new_strs: Vec<&str> = new_lines.iter().map(|(_, s)| *s).collect();

    let ops = diff_lines(&old_strs, &new_strs);
    let mut edits = Vec::new();

    let mut i = 0;
    let mut old_cursor = 0usize;
    while i < ops.len() {
        if let DiffOp::Equal(oi, _) = ops[i] {
            old_cursor = old_lines[oi].0 + old_lines[oi].1.len();
            i += 1;
            continue;
        }

        let range_start = old_cursor;
        let mut range_end = old_cursor;
        let mut replacement = String::new();

        while i < ops.len() {
            match ops[i] {
                DiffOp::Equal(_, _) => break,
                DiffOp::Delete(oi) => {
                    range_end = old_lines[oi].0 + old_lines[oi].1.len();
                    old_cursor = range_end;
                }
                DiffOp::Insert(ni) => {
                    replacement.push_str(new_lines[ni].1);
                }
            }
            i += 1;
        }

        // Refine hunk by trimming shared UTF-8 char prefix/suffix for tighter LSP edits.
        let orig_slice = &original[range_start..range_end];
        let (trim_start, trim_end_orig, trim_end_rep) = trim_common_edges(orig_slice, &replacement);
        edits.push(TextEdit {
            range: TextRange::new(range_start + trim_start, range_start + trim_end_orig),
            replacement: replacement[trim_start..trim_end_rep].to_string(),
        });
    }

    edits
}

pub(crate) fn trim_common_edges(a: &str, b: &str) -> (usize, usize, usize) {
    let mut prefix = 0;
    for (ca, cb) in a.chars().zip(b.chars()) {
        if ca == cb {
            prefix += ca.len_utf8();
        } else {
            break;
        }
    }

    let a_rem = &a[prefix..];
    let b_rem = &b[prefix..];
    let mut suffix = 0;
    for (ca, cb) in a_rem.chars().rev().zip(b_rem.chars().rev()) {
        if ca == cb {
            suffix += ca.len_utf8();
        } else {
            break;
        }
    }

    (prefix, a.len() - suffix, b.len() - suffix)
}

/// Generates a standard unified diff between `original` and `formatted` for `path`.
/// Returns an empty string when `original == formatted`.
pub fn unified_diff(path: &str, original: &str, formatted: &str) -> String {
    if original == formatted {
        return String::new();
    }

    let old_lines = split_lines_with_offsets(original);
    let new_lines = split_lines_with_offsets(formatted);
    let old_strs: Vec<&str> = old_lines.iter().map(|(_, s)| *s).collect();
    let new_strs: Vec<&str> = new_lines.iter().map(|(_, s)| *s).collect();

    let ops = diff_lines(&old_strs, &new_strs);
    const CONTEXT: usize = 3;

    // Locate indices of all non-Equal operations.
    let change_indices: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter_map(|(idx, op)| (!matches!(op, DiffOp::Equal(_, _))).then_some(idx))
        .collect();

    if change_indices.is_empty() {
        return String::new();
    }

    // Group changes into hunks with up to `CONTEXT` surrounding equal ops.
    let mut hunks: Vec<(usize, usize)> = Vec::new();
    for idx in change_indices {
        let start = idx.saturating_sub(CONTEXT);
        let end = (idx + CONTEXT + 1).min(ops.len());
        if let Some(last) = hunks.last_mut()
            && start <= last.1
        {
            last.1 = last.1.max(end);
        } else {
            hunks.push((start, end));
        }
    }

    let mut out = String::new();
    if path.starts_with('/') {
        out.push_str(&format!("--- {path}\n+++ {path}\n"));
    } else {
        out.push_str(&format!("--- a/{path}\n+++ b/{path}\n"));
    }

    for (hunk_start, hunk_end) in hunks {
        let slice = &ops[hunk_start..hunk_end];

        let mut old_count = 0usize;
        let mut new_count = 0usize;
        let mut first_old: Option<usize> = None;
        let mut first_new: Option<usize> = None;

        for op in slice {
            match *op {
                DiffOp::Equal(oi, ni) => {
                    first_old.get_or_insert(oi);
                    first_new.get_or_insert(ni);
                    old_count += 1;
                    new_count += 1;
                }
                DiffOp::Delete(oi) => {
                    first_old.get_or_insert(oi);
                    old_count += 1;
                }
                DiffOp::Insert(ni) => {
                    first_new.get_or_insert(ni);
                    new_count += 1;
                }
            }
        }

        let old_start = match first_old {
            Some(i) => i + 1,
            None => {
                // Pure insertion: find preceding old line count
                ops[..hunk_start]
                    .iter()
                    .filter(|op| matches!(op, DiffOp::Equal(_, _) | DiffOp::Delete(_)))
                    .count()
            }
        };
        let new_start = match first_new {
            Some(j) => j + 1,
            None => ops[..hunk_start]
                .iter()
                .filter(|op| matches!(op, DiffOp::Equal(_, _) | DiffOp::Insert(_)))
                .count(),
        };

        out.push_str(&format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
        ));

        for op in slice {
            match *op {
                DiffOp::Equal(oi, _) => write_diff_line(&mut out, ' ', old_strs[oi]),
                DiffOp::Delete(oi) => write_diff_line(&mut out, '-', old_strs[oi]),
                DiffOp::Insert(ni) => write_diff_line(&mut out, '+', new_strs[ni]),
            }
        }
    }

    out
}

fn write_diff_line(out: &mut String, prefix: char, line_with_eol: &str) {
    let (body, has_eol) = strip_eol(line_with_eol);
    out.push(prefix);
    out.push_str(body);
    out.push('\n');
    if !has_eol {
        out.push_str("\\ No newline at end of file\n");
    }
}

fn strip_eol(line: &str) -> (&str, bool) {
    if let Some(s) = line.strip_suffix("\r\n") {
        (s, true)
    } else if let Some(s) = line.strip_suffix('\n') {
        (s, true)
    } else if let Some(s) = line.strip_suffix('\r') {
        (s, true)
    } else {
        (line, false)
    }
}
