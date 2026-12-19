//! Pass 1: Sorting and grouping contiguous `using` directives (Roslyn-compatible).

use std::cmp::Ordering;

use csfmt_config::FormatOptions;
use csfmt_syntax::{SyntaxError, SyntaxKind, SyntaxNode, SyntaxToken, TextRange};

use crate::TextEdit;
use crate::cst::{apply_edits, overlaps_any_error, target_eol};

/// Sorts contiguous `using` directive blocks at compilation-unit and namespace level.
pub(crate) fn format_usings(
    source: &str,
    root: &SyntaxNode,
    errors: &[SyntaxError],
    options: &FormatOptions,
) -> String {
    let eol = target_eol(source, options);
    let mut edits = Vec::new();
    collect_container_edits(source, root, errors, options, eol, &mut edits);
    apply_edits(source, edits)
}

fn collect_container_edits(
    source: &str,
    container: &SyntaxNode,
    errors: &[SyntaxError],
    options: &FormatOptions,
    eol: &str,
    edits: &mut Vec<TextEdit>,
) {
    let children = container.children();
    let mut i = 0;

    while i < children.len() {
        if let Some(node) = children[i].as_node() {
            if node.kind() == SyntaxKind::UsingDirective {
                let start = i;
                while i < children.len()
                    && children[i]
                        .as_node()
                        .is_some_and(|n| n.kind() == SyntaxKind::UsingDirective)
                {
                    i += 1;
                }
                let run: Vec<&SyntaxNode> = children[start..i]
                    .iter()
                    .filter_map(|c| c.as_node())
                    .collect();
                if run.len() >= 2 {
                    process_using_run(source, &run, errors, options, eol, edits);
                }
                continue;
            }

            if matches!(
                node.kind(),
                SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration
            ) {
                collect_container_edits(source, node, errors, options, eol, edits);
            }
        }
        i += 1;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum UsingKind {
    Namespace {
        name: String,
        root_segment: String,
        is_system: bool,
    },
    Static {
        target: String,
        root_segment: String,
        is_system: bool,
    },
    Alias {
        alias: String,
        target: String,
    },
}

struct UsingEntry {
    is_global: bool,
    kind: UsingKind,
    /// Leading comment lines attached specifically to this directive (non-first items only).
    leading_comments: String,
    /// The directive code itself (trimmed) plus any trailing inline comment.
    code_with_trailing: String,
    original_index: usize,
}

impl UsingEntry {
    fn category_rank(&self) -> u8 {
        match self.kind {
            UsingKind::Namespace { .. } => 0,
            UsingKind::Static { .. } => 1,
            UsingKind::Alias { .. } => 2,
        }
    }

    fn is_system(&self) -> bool {
        match &self.kind {
            UsingKind::Namespace { is_system, .. } | UsingKind::Static { is_system, .. } => {
                *is_system
            }
            UsingKind::Alias { .. } => false,
        }
    }

    fn group_key(&self) -> (bool, u8, &str) {
        let seg = match &self.kind {
            UsingKind::Namespace { root_segment, .. }
            | UsingKind::Static { root_segment, .. } => root_segment.as_str(),
            UsingKind::Alias { .. } => "",
        };
        (self.is_global, self.category_rank(), seg)
    }

    fn cmp_roslyn(&self, other: &Self, sort_system_first: bool) -> Ordering {
        // 1. `global using` before non-global `using`
        other
            .is_global
            .cmp(&self.is_global)
            // 2. Normal namespace imports -> `using static` -> `using Alias = ...`
            .then_with(|| self.category_rank().cmp(&other.category_rank()))
            // 3. `System` / `System.*` first (when enabled)
            .then_with(|| {
                if sort_system_first {
                    other.is_system().cmp(&self.is_system())
                } else {
                    Ordering::Equal
                }
            })
            // 4. Primary name comparison (segment-by-segment, case-insensitive then case-sensitive)
            .then_with(|| match (&self.kind, &other.kind) {
                (
                    UsingKind::Namespace { name: a, .. },
                    UsingKind::Namespace { name: b, .. },
                ) => cmp_namespace_names(a, b),
                (
                    UsingKind::Static { target: a, .. },
                    UsingKind::Static { target: b, .. },
                ) => cmp_namespace_names(a, b),
                (
                    UsingKind::Alias {
                        alias: a_alias,
                        target: a_target,
                    },
                    UsingKind::Alias {
                        alias: b_alias,
                        target: b_target,
                    },
                ) => cmp_ident_ci(a_alias, b_alias)
                    .then_with(|| cmp_namespace_names(a_target, b_target)),
                _ => Ordering::Equal,
            })
            .then_with(|| self.original_index.cmp(&other.original_index))
    }
}

fn process_using_run(
    source: &str,
    run: &[&SyntaxNode],
    errors: &[SyntaxError],
    options: &FormatOptions,
    eol: &str,
    edits: &mut Vec<TextEdit>,
) {
    // Safety: skip if any directive overlaps a syntax error, lacks `;`, or has preprocessor directives interleaved.
    for (idx, node) in run.iter().enumerate() {
        if overlaps_any_error(node.trimmed_range(), errors) {
            return;
        }
        let Some(last_tok) = node.last_token() else {
            return;
        };
        if last_tok.kind != SyntaxKind::Semicolon {
            return;
        }
        // Check all tokens inside the directive for preprocessor directives.
        for (tok_pos, tok) in node.tokens().enumerate() {
            let check_leading = idx > 0 || tok_pos > 0;
            if check_leading
                && tok
                    .leading_trivia
                    .iter()
                    .any(|t| t.kind == SyntaxKind::PreprocessorDirective)
            {
                return;
            }
            if tok
                .trailing_trivia
                .iter()
                .any(|t| t.kind == SyntaxKind::PreprocessorDirective)
            {
                return;
            }
        }
    }

    // Also skip if the first directive has a conditional preprocessor directive (`#if`/`#elif`/`#else`)
    // AND we can't be sure it's not partially interleaved — actually `#if` before run[0] with no
    // preprocessor inside run[1..] means the entire run is inside the same conditional branch.
    // Still, check if any directive in the run contains an unclosed Error node.
    for node in run {
        if node.descendants().any(|d| d.kind() == SyntaxKind::Error) {
            return;
        }
    }

    let Some(first_tok) = run[0].first_token() else {
        return;
    };
    let Some(last_tok) = run[run.len() - 1].last_token() else {
        return;
    };

    // Determine existing line indentation of the first using directive so sorted lines align cleanly
    // even before the indentation pass runs.
    let indent_prefix = leading_indent_of_token(first_tok);

    let replace_start = first_tok.range.start;
    let replace_end = trailing_inline_end(last_tok);
    if replace_start >= replace_end || replace_end > source.len() {
        return;
    }

    let mut entries: Vec<UsingEntry> = Vec::with_capacity(run.len());
    for (idx, node) in run.iter().enumerate() {
        let Some(entry) = parse_using_entry(source, node, idx) else {
            return;
        };
        entries.push(entry);
    }

    entries.sort_by(|a, b| a.cmp_roslyn(b, options.sort_system_directives_first));

    let mut replacement = String::with_capacity(replace_end - replace_start + 16);
    for (idx, entry) in entries.iter().enumerate() {
        if idx > 0 {
            replacement.push_str(eol);
            if options.separate_import_directive_groups
                && entries[idx - 1].group_key() != entry.group_key()
            {
                replacement.push_str(eol);
            }
            if !entry.leading_comments.is_empty() {
                for comment_line in entry.leading_comments.lines() {
                    let trimmed = comment_line.trim();
                    if !trimmed.is_empty() {
                        replacement.push_str(&indent_prefix);
                        replacement.push_str(trimmed);
                        replacement.push_str(eol);
                    }
                }
            }
            replacement.push_str(&indent_prefix);
        } else if !entry.leading_comments.is_empty() {
            // Note: idx == 0 starts at `first_tok.range.start`, which already has `indent_prefix` before it.
            let mut first_comment = true;
            for comment_line in entry.leading_comments.lines() {
                let trimmed = comment_line.trim();
                if !trimmed.is_empty() {
                    if !first_comment {
                        replacement.push_str(&indent_prefix);
                    }
                    first_comment = false;
                    replacement.push_str(trimmed);
                    replacement.push_str(eol);
                }
            }
            if !first_comment {
                replacement.push_str(&indent_prefix);
            }
        }
        replacement.push_str(&entry.code_with_trailing);
    }

    if replacement != source[replace_start..replace_end] {
        edits.push(TextEdit {
            range: TextRange::new(replace_start, replace_end),
            replacement,
        });
    }
}

fn parse_using_entry(source: &str, node: &SyntaxNode, idx: usize) -> Option<UsingEntry> {
    let tokens: Vec<&SyntaxToken> = node
        .tokens()
        .filter(|t| t.kind != SyntaxKind::Eof)
        .collect();
    if tokens.len() < 3 {
        return None;
    }

    let first_tok = tokens[0];
    let last_tok = *tokens.last()?;

    let mut pos = 0;
    let is_global = tokens.get(pos).is_some_and(|t| t.is_keyword("global"));
    if is_global {
        pos += 1;
    }
    if !tokens.get(pos).is_some_and(|t| t.is_keyword("using")) {
        return None;
    }
    pos += 1;
    if tokens.get(pos).is_some_and(|t| t.is_keyword("unsafe")) {
        pos += 1;
    }

    let kind = if tokens.get(pos).is_some_and(|t| t.is_keyword("static")) {
        pos += 1;
        let target = collect_name_text(&tokens[pos..tokens.len() - 1]);
        let (root_segment, is_system) = extract_root_segment(&target);
        UsingKind::Static {
            target,
            root_segment,
            is_system,
        }
    } else if tokens.get(pos + 1).is_some_and(|t| t.text == "=") {
        let alias = tokens[pos].text.clone();
        let target = collect_name_text(&tokens[pos + 2..tokens.len() - 1]);
        UsingKind::Alias { alias, target }
    } else {
        let name = collect_name_text(&tokens[pos..tokens.len() - 1]);
        let (root_segment, is_system) = extract_root_segment(&name);
        UsingKind::Namespace {
            name,
            root_segment,
            is_system,
        }
    };

    // Preserve comments attached directly to non-first directives.
    let mut leading_comments = String::new();
    if idx > 0 {
        for trivia in &first_tok.leading_trivia {
            if matches!(
                trivia.kind,
                SyntaxKind::SingleLineComment
                    | SyntaxKind::MultiLineComment
                    | SyntaxKind::XmlDocComment
            ) {
                leading_comments.push_str(&trivia.text);
                leading_comments.push('\n');
            }
        }
    }

    let code_end = trailing_inline_end(last_tok);
    let code_with_trailing = source.get(first_tok.range.start..code_end)?.to_string();

    Some(UsingEntry {
        is_global,
        kind,
        leading_comments,
        code_with_trailing,
        original_index: idx,
    })
}

fn collect_name_text(tokens: &[&SyntaxToken]) -> String {
    let mut out = String::new();
    for tok in tokens {
        out.push_str(&tok.text);
    }
    out
}

fn extract_root_segment(name: &str) -> (String, bool) {
    let stripped = name.strip_prefix("global::").unwrap_or(name);
    let root = stripped
        .split(['.', '<'])
        .next()
        .unwrap_or(stripped)
        .to_string();
    let is_system = root == "System";
    (root, is_system)
}

fn leading_indent_of_token(tok: &SyntaxToken) -> String {
    if let Some(last) = tok.leading_trivia.last()
        && last.kind == SyntaxKind::Whitespace
    {
        return last.text.clone();
    }
    String::new()
}

/// Byte end of `tok` including any inline trailing whitespace/comment before its trailing `EndOfLine`.
fn trailing_inline_end(tok: &SyntaxToken) -> usize {
    let mut end = tok.range.end;
    let mut has_inline_comment = false;
    for trivia in &tok.trailing_trivia {
        if trivia.kind == SyntaxKind::EndOfLine {
            break;
        }
        if matches!(
            trivia.kind,
            SyntaxKind::SingleLineComment
                | SyntaxKind::MultiLineComment
                | SyntaxKind::XmlDocComment
        ) {
            has_inline_comment = true;
            end = trivia.range.end;
        }
    }
    if has_inline_comment {
        end
    } else {
        tok.range.end
    }
}

fn cmp_ident_ci(a: &str, b: &str) -> Ordering {
    for (ca, cb) in a.chars().zip(b.chars()) {
        let la = ca.to_ascii_lowercase();
        let lb = cb.to_ascii_lowercase();
        if la != lb {
            return la.cmp(&lb);
        }
    }
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

fn cmp_namespace_names(a: &str, b: &str) -> Ordering {
    let a_clean = a.strip_prefix("global::").unwrap_or(a);
    let b_clean = b.strip_prefix("global::").unwrap_or(b);
    let mut a_segs = a_clean.split('.');
    let mut b_segs = b_clean.split('.');
    loop {
        match (a_segs.next(), b_segs.next()) {
            (Some(sa), Some(sb)) => {
                let ord = cmp_ident_ci(sa, sb);
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (None, None) => return a.cmp(b),
        }
    }
}
