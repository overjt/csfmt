//! `dotnet format style`'s `OrganizeImportsFormatter`: Roslyn's
//! `CSharpOrganizeImportsService` (`UsingsAndExternAliasesOrganizer.Organize`) run on the
//! `extern alias` / `using` directives of the compilation unit and of every namespace.
//!
//! It keeps each directive's own trivia like Roslyn does:
//!
//! - nothing moves when the directives span a preprocessor directive, or when sorting
//!   leaves the order unchanged;
//! - otherwise the banner (leading comments followed by a blank line, everything up to the
//!   last preprocessor directive) of the first directive stays first, every directive but
//!   the last ends with a newline (the first newline of the directives, else the fallback
//!   newline), and the leading blank lines (bare end-of-line trivia) of every directive are
//!   removed;
//! - with `dotnet_separate_import_directive_groups`, a newline is prepended to each
//!   directive that starts a new group and has no line break in its leading trivia.

use std::cmp::Ordering;

use csfmt_config::FormatOptions;
use csfmt_syntax::{SyntaxError, SyntaxKind, SyntaxNode, SyntaxToken, SyntaxTrivia};

use crate::TextEdit;
use crate::cst::apply_edits;

/// Organizes the directives of `root` (parsed from `source`). `fallback_newline` is the
/// newline written when none of the directives ends with one (Roslyn's
/// `OrganizeImportsOptions.NewLine`).
pub(crate) fn organize_imports(
    source: &str,
    root: &SyntaxNode,
    errors: &[SyntaxError],
    options: &FormatOptions,
    fallback_newline: &str,
) -> String {
    let mut edits = Vec::new();
    visit(source, root, errors, options, fallback_newline, &mut edits);
    if edits.is_empty() {
        return source.to_string();
    }
    apply_edits(source, edits)
}

fn visit(
    source: &str,
    container: &SyntaxNode,
    errors: &[SyntaxError],
    options: &FormatOptions,
    newline: &str,
    edits: &mut Vec<TextEdit>,
) {
    let directives: Vec<&SyntaxNode> = container
        .child_nodes()
        .filter(|n| matches!(n.kind(), SyntaxKind::UsingDirective | SyntaxKind::ExternAliasDirective))
        .collect();
    if !directives.is_empty() {
        organize_list(source, &directives, errors, options, newline, edits);
    }
    for child in container.child_nodes() {
        if matches!(
            child.kind(),
            SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration
        ) {
            visit(source, child, errors, options, newline, edits);
        }
    }
}

/// One directive split like Roslyn's node: leading trivia, the text from its first to its
/// last token, trailing trivia.
#[derive(Clone)]
struct Item<'a> {
    leading: Vec<&'a SyntaxTrivia>,
    body: &'a str,
    trailing: Vec<&'a SyntaxTrivia>,
    key: Key,
}

#[derive(Clone)]
struct Key {
    /// Roslyn's `UsingKind`: Extern, GlobalNamespace, GlobalUsingStatic, GlobalAlias,
    /// Namespace, UsingStatic, Alias.
    kind: u8,
    /// Extern alias / using alias identifier (value text).
    alias: Option<String>,
    /// The alias identifier directly follows `using`.
    alias_first: bool,
    /// The imported name split in parts (`None`: not a name, e.g. `using X = int[];`).
    name: Option<Vec<NamePart>>,
    /// Value text of the name's first token (`NeedsGrouping`).
    first_token: String,
    is_static: bool,
    is_alias: bool,
}

#[derive(Clone, Debug)]
struct NamePart {
    ident: String,
    /// `Some(type arguments)` for a generic name.
    type_args: Option<Vec<String>>,
    /// The part is the first token after `using` / `static` (`TokenComparer`'s `System`
    /// special case).
    first: bool,
}

fn organize_list(
    source: &str,
    nodes: &[&SyntaxNode],
    errors: &[SyntaxError],
    options: &FormatOptions,
    fallback_newline: &str,
    edits: &mut Vec<TextEdit>,
) {
    // A directive with a syntax error has no reliable shape: leave the list alone.
    if nodes.iter().any(|n| {
        let r = n.range();
        errors.iter().any(|e| e.range.start < r.end && r.start < e.range.end.max(e.range.start + 1))
            || n.descendants().any(|d| d.kind() == SyntaxKind::Error)
    }) {
        return;
    }
    let mut items = Vec::with_capacity(nodes.len());
    for node in nodes {
        let Some(item) = split_item(source, node) else {
            return;
        };
        items.push(item);
    }
    let full_start = full_start(nodes[0]);
    let full_end = full_end(nodes[nodes.len() - 1]);
    let original_text = &source[full_start..full_end];

    // The first end-of-line trivia in the trailing trivia of the directives.
    let newline: String = items
        .iter()
        .find_map(|it| it.trailing.iter().find(|t| t.kind == SyntaxKind::EndOfLine))
        .map(|t| t.text.clone())
        .unwrap_or_else(|| fallback_newline.to_string());

    // Owned copies of the trivia so they can be edited.
    let mut work: Vec<OwnedItem> = items.iter().map(OwnedItem::from).collect();

    if !spans_preprocessor_directive(nodes) {
        let banner = strip_banner(&mut work[0].leading, full_start == 0);
        let system_first = options.sort_system_directives_first;
        let mut order: Vec<usize> = (0..work.len()).collect();
        // Stable, like LINQ's `OrderBy`.
        order.sort_by(|&a, &b| compare(&work[a].key, &work[b].key, system_first));
        if order.iter().enumerate().any(|(i, &j)| i != j) {
            let mut sorted: Vec<OwnedItem> = order.iter().map(|&i| work[i].clone()).collect();
            // `EnsureNewLines`.
            let last = sorted.len() - 1;
            for item in &mut sorted[..last] {
                if item.trailing.last().is_none_or(|t| t.0 != SyntaxKind::EndOfLine) {
                    item.trailing.push((SyntaxKind::EndOfLine, newline.clone()));
                }
            }
            for item in &mut sorted {
                let skip = item
                    .leading
                    .iter()
                    .take_while(|t| t.0 == SyntaxKind::EndOfLine)
                    .count();
                item.leading.drain(..skip);
            }
            let mut first_leading = banner;
            first_leading.append(&mut sorted[0].leading);
            sorted[0].leading = first_leading;
            work = sorted;
        } else {
            // Unchanged order: the banner goes back where it was.
            let mut first_leading = banner;
            first_leading.append(&mut work[0].leading);
            work[0].leading = first_leading;
        }
    }

    if options.separate_import_directive_groups {
        let first_using = work.iter().position(|it| it.key.kind != 0);
        if let Some(fu) = first_using {
            if fu > 0 && !work[fu].leading.iter().any(|t| t.0 == SyntaxKind::EndOfLine) {
                work[fu].leading.insert(0, (SyntaxKind::EndOfLine, newline.clone()));
            }
            for i in fu + 1..work.len() {
                if needs_grouping(&work[i - 1].key, &work[i].key)
                    && !work[i].leading.iter().any(|t| t.0 == SyntaxKind::EndOfLine)
                {
                    work[i].leading.insert(0, (SyntaxKind::EndOfLine, newline.clone()));
                }
            }
        }
    }

    let mut text = String::with_capacity(original_text.len() + 16);
    for item in &work {
        for (_, t) in &item.leading {
            text.push_str(t);
        }
        text.push_str(&item.body);
        for (_, t) in &item.trailing {
            text.push_str(t);
        }
    }
    if text != original_text {
        edits.push(TextEdit {
            range: csfmt_syntax::TextRange::new(full_start, full_end),
            replacement: text,
        });
    }
}

#[derive(Clone)]
struct OwnedItem {
    leading: Vec<(SyntaxKind, String)>,
    body: String,
    trailing: Vec<(SyntaxKind, String)>,
    key: Key,
}

impl From<&Item<'_>> for OwnedItem {
    fn from(it: &Item<'_>) -> Self {
        OwnedItem {
            leading: it.leading.iter().map(|t| (t.kind, t.text.clone())).collect(),
            body: it.body.to_string(),
            trailing: it.trailing.iter().map(|t| (t.kind, t.text.clone())).collect(),
            key: it.key.clone(),
        }
    }
}

fn full_start(node: &SyntaxNode) -> usize {
    node.first_token().map_or(node.range().start, |t| t.full_range().start)
}

fn full_end(node: &SyntaxNode) -> usize {
    node.last_token().map_or(node.range().end, |t| t.full_range().end)
}

fn split_item<'a>(source: &'a str, node: &'a SyntaxNode) -> Option<Item<'a>> {
    let tokens: Vec<&SyntaxToken> = node.tokens().filter(|t| t.kind != SyntaxKind::Eof).collect();
    let first = *tokens.first()?;
    let last = *tokens.last()?;
    if last.kind != SyntaxKind::Semicolon {
        return None;
    }
    let body = source.get(first.range.start..last.range.end)?;
    let key = directive_key(node, &tokens)?;
    Some(Item {
        leading: first.leading_trivia.iter().collect(),
        body,
        trailing: last.trailing_trivia.iter().collect(),
        key,
    })
}

fn value_text(tok: &SyntaxToken) -> String {
    tok.text.strip_prefix('@').unwrap_or(&tok.text).to_string()
}

fn directive_key(node: &SyntaxNode, tokens: &[&SyntaxToken]) -> Option<Key> {
    let body = &tokens[..tokens.len() - 1];
    if node.kind() == SyntaxKind::ExternAliasDirective {
        // `extern alias X;`
        let ident = body.last()?;
        return Some(Key {
            kind: 0,
            alias: Some(value_text(ident)),
            alias_first: false,
            name: None,
            first_token: String::new(),
            is_static: false,
            is_alias: false,
        });
    }
    let mut pos = 0;
    let is_global = body.first().is_some_and(|t| t.text == "global")
        && body.get(1).is_some_and(|t| t.text == "using");
    if is_global {
        pos += 1;
    }
    if body.get(pos).is_none_or(|t| t.text != "using") {
        return None;
    }
    pos += 1;
    let mut is_static = false;
    if body.get(pos).is_some_and(|t| t.text == "static") {
        is_static = true;
        pos += 1;
    }
    let mut after_unsafe = false;
    if body.get(pos).is_some_and(|t| t.text == "unsafe") {
        after_unsafe = true;
        pos += 1;
    }
    let mut alias = None;
    if body.get(pos + 1).is_some_and(|t| t.text == "=") {
        alias = Some(value_text(body[pos]));
        pos += 2;
    }
    let name_tokens = &body[pos..];
    if name_tokens.is_empty() {
        return None;
    }
    let is_alias = alias.is_some();
    // `TokenComparer`'s `System` special case applies to tokens right after `using` or
    // `static`: the alias identifier, or the first part of the imported name.
    let name = decompose_name(name_tokens, !is_alias && !after_unsafe);
    let kind = match (is_global, is_alias, is_static) {
        (true, true, _) => 3,
        (true, false, true) => 2,
        (true, false, false) => 1,
        (false, true, _) => 6,
        (false, false, true) => 5,
        (false, false, false) => 4,
    };
    Some(Key {
        kind,
        alias,
        alias_first: !after_unsafe,
        name,
        first_token: value_text(name_tokens[0]),
        is_static,
        is_alias,
    })
}

/// Splits a name into its simple-name parts (`A.B<C>.D` -> `A`, `B<C>`, `D`; `global::A`
/// -> `global`, `A`). `None` when the tokens are not a name (`int[]`, a tuple, ...).
fn decompose_name(tokens: &[&SyntaxToken], first_after_keyword: bool) -> Option<Vec<NamePart>> {
    let mut parts: Vec<NamePart> = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i];
        if tok.kind != SyntaxKind::Identifier && !(tok.text == "global" && parts.is_empty()) {
            return None;
        }
        let mut part = NamePart {
            ident: value_text(tok),
            type_args: None,
            first: parts.is_empty() && first_after_keyword,
        };
        i += 1;
        if i < tokens.len() && tokens[i].text == "<" {
            let mut depth = 0usize;
            let mut args = Vec::new();
            let mut cur = String::new();
            while i < tokens.len() {
                let t = &tokens[i].text;
                match t.as_str() {
                    "<" => {
                        depth += 1;
                        if depth > 1 {
                            cur.push_str(t);
                        }
                    }
                    ">" | ">>" => {
                        depth = depth.saturating_sub(t.len());
                        if depth == 0 {
                            args.push(std::mem::take(&mut cur));
                            i += 1;
                            break;
                        }
                        cur.push_str(t);
                    }
                    "," if depth == 1 => args.push(std::mem::take(&mut cur)),
                    _ => cur.push_str(t),
                }
                i += 1;
            }
            part.type_args = Some(args);
        }
        parts.push(part);
        if i < tokens.len() {
            match tokens[i].text.as_str() {
                "." | "::" => i += 1,
                _ => return None,
            }
            if i == tokens.len() {
                return None;
            }
        }
    }
    Some(parts)
}

/// `UsingsAndExternAliasesDirectiveComparer`.
fn compare(a: &Key, b: &Key, system_first: bool) -> Ordering {
    if a.kind != b.kind {
        return a.kind.cmp(&b.kind);
    }
    match a.kind {
        0 | 3 | 6 => {
            let c = compare_tokens(
                a.alias.as_deref().unwrap_or(""),
                a.alias_first,
                b.alias.as_deref().unwrap_or(""),
                b.alias_first,
                system_first,
            );
            if a.kind == 0 {
                return c;
            }
            if c == Ordering::Equal
                && let (Some(x), Some(y)) = (&a.name, &b.name)
            {
                return compare_names(x, y, system_first);
            }
            c
        }
        _ => match (&a.name, &b.name) {
            (Some(x), Some(y)) => compare_names(x, y, system_first),
            (None, None) => Ordering::Equal,
            (None, _) => Ordering::Less,
            (_, None) => Ordering::Greater,
        },
    }
}

/// `TokenComparer`.
fn compare_tokens(a: &str, a_first: bool, b: &str, b_first: bool, system_first: bool) -> Ordering {
    if system_first && a_first && b_first {
        match (a == "System", b == "System") {
            (true, false) => return Ordering::Less,
            (false, true) => return Ordering::Greater,
            _ => {}
        }
    }
    compare_culture(a, b)
}

/// `CultureInfo.InvariantCulture.CompareInfo.Compare` with `IgnoreCase | IgnoreNonSpace |
/// IgnoreWidth`, then without `IgnoreCase` (ICU root collation: punctuation before digits
/// before letters, case-insensitive first, then lowercase before uppercase).
fn compare_culture(a: &str, b: &str) -> Ordering {
    fn primary(c: char) -> (u8, u32) {
        if c.is_ascii_digit() {
            (2, c as u32)
        } else if c.is_alphabetic() {
            (3, c.to_lowercase().next().unwrap_or(c) as u32)
        } else {
            (1, c as u32)
        }
    }
    let pa: Vec<(u8, u32)> = a.chars().map(primary).collect();
    let pb: Vec<(u8, u32)> = b.chars().map(primary).collect();
    match pa.cmp(&pb) {
        Ordering::Equal => {}
        other => return other,
    }
    for (ca, cb) in a.chars().zip(b.chars()) {
        if ca != cb {
            // Same primary weight: differ by case only. Lowercase sorts first.
            return match (ca.is_lowercase(), cb.is_lowercase()) {
                (true, false) => Ordering::Less,
                (false, true) => Ordering::Greater,
                _ => ca.cmp(&cb),
            };
        }
    }
    Ordering::Equal
}

/// `NameSyntaxComparer`.
fn compare_names(x: &[NamePart], y: &[NamePart], system_first: bool) -> Ordering {
    if x.len() == 1 && y.len() == 1 {
        return compare_parts(&x[0], &y[0], system_first);
    }
    for (a, b) in x.iter().zip(y) {
        let c = compare_parts(a, b, system_first);
        if c != Ordering::Equal {
            return c;
        }
    }
    x.len().cmp(&y.len())
}

fn compare_parts(a: &NamePart, b: &NamePart, system_first: bool) -> Ordering {
    let c = compare_tokens(&a.ident, a.first, &b.ident, b.first, system_first);
    match (&a.type_args, &b.type_args) {
        (None, None) => c,
        // `Goo` before `Goo<T>`; Roslyn also answers -1 for `Goo<T>` vs `Goo`.
        (None, Some(_)) | (Some(_), None) => {
            if c != Ordering::Equal {
                c
            } else {
                Ordering::Less
            }
        }
        (Some(xa), Some(ya)) => {
            if c != Ordering::Equal {
                return c;
            }
            match xa.len().cmp(&ya.len()) {
                Ordering::Equal => {}
                other => return other,
            }
            for (p, q) in xa.iter().zip(ya) {
                let c = compare_culture(p, q);
                if c != Ordering::Equal {
                    return c;
                }
            }
            Ordering::Equal
        }
    }
}

/// `UsingsAndExternAliasesOrganizer.NeedsGrouping`.
fn needs_grouping(a: &Key, b: &Key) -> bool {
    if a.is_alias && b.is_alias {
        return false;
    }
    if a.is_static && !a.is_alias && b.is_static && !b.is_alias {
        return false;
    }
    let a_ns = !a.is_static && !a.is_alias;
    let b_ns = !b.is_static && !b.is_alias;
    if a_ns && b_ns {
        return a.first_token != b.first_token;
    }
    true
}

/// `SpansPreprocessorDirective`: a directive in the trivia between the first and the last
/// token of the directives.
fn spans_preprocessor_directive(nodes: &[&SyntaxNode]) -> bool {
    let tokens: Vec<&SyntaxToken> = nodes
        .iter()
        .flat_map(|n| n.tokens())
        .filter(|t| t.kind != SyntaxKind::Eof)
        .collect();
    let is_directive = |t: &SyntaxTrivia| t.kind == SyntaxKind::PreprocessorDirective;
    tokens.windows(2).any(|w| {
        w[0].trailing_trivia.iter().any(is_directive) || w[1].leading_trivia.iter().any(is_directive)
    })
}

/// `GetNodeWithoutLeadingBannerAndPreprocessorDirectives`: removes from `leading` (and
/// returns) everything up to its last preprocessor directive, then as many banners
/// (comment lines followed by blank lines, or at the start of the file comment lines
/// followed by any blank lines) and blank lines as possible.
fn strip_banner(leading: &mut Vec<(SyntaxKind, String)>, at_file_start: bool) -> Vec<(SyntaxKind, String)> {
    let mut stripped = Vec::new();
    if let Some(pp) = leading.iter().rposition(|t| t.0 == SyntaxKind::PreprocessorDirective) {
        // Roslyn's directive trivia includes its line break.
        let mut end = pp + 1;
        if leading.get(end).is_some_and(|t| t.0 == SyntaxKind::EndOfLine) {
            end += 1;
        }
        stripped.extend(leading.drain(..end));
    }
    let kinds: Vec<SyntaxKind> = leading.iter().map(|t| t.0).collect();
    let mut index = 0;
    loop {
        if let Some(i) = match_blank_lines(&kinds, index, true) {
            index = i;
        } else if let Some(i) = match_banner(&kinds, index) {
            index = i;
        } else if at_file_start && let Some(i) = match_file_banner(&kinds, index) {
            index = i;
        } else {
            break;
        }
    }
    stripped.extend(leading.drain(..index));
    stripped
}

fn skip_whitespace(kinds: &[SyntaxKind], mut i: usize) -> usize {
    while kinds.get(i) == Some(&SyntaxKind::Whitespace) {
        i += 1;
    }
    i
}

/// `(whitespace* newline)+` (or `*` when `one_or_more` is false); `None` when no match.
fn match_blank_lines(kinds: &[SyntaxKind], start: usize, one_or_more: bool) -> Option<usize> {
    let mut i = start;
    let mut count = 0;
    loop {
        let j = skip_whitespace(kinds, i);
        if kinds.get(j) == Some(&SyntaxKind::EndOfLine) {
            i = j + 1;
            count += 1;
        } else {
            break;
        }
    }
    if one_or_more && count == 0 { None } else { Some(i) }
}

/// `(whitespace* comment whitespace* newline)+`, a comment being a single-line, multi-line or
/// documentation comment (`AbstractFileBannerFacts`). Roslyn's `///` trivia ends with its line
/// break: the line break after one is part of it, so the `newline` is the next one.
fn match_comment_lines(kinds: &[SyntaxKind], start: usize) -> Option<usize> {
    let mut i = start;
    let mut count = 0;
    loop {
        let j = skip_whitespace(kinds, i);
        let comment_end = match kinds.get(j) {
            Some(SyntaxKind::SingleLineComment | SyntaxKind::MultiLineComment) => j + 1,
            Some(SyntaxKind::XmlDocComment) if kinds.get(j + 1) == Some(&SyntaxKind::EndOfLine) => j + 2,
            Some(SyntaxKind::XmlDocComment) => j + 1,
            _ => break,
        };
        let k = skip_whitespace(kinds, comment_end);
        if kinds.get(k) != Some(&SyntaxKind::EndOfLine) {
            break;
        }
        i = k + 1;
        count += 1;
    }
    if count == 0 { None } else { Some(i) }
}

fn match_banner(kinds: &[SyntaxKind], start: usize) -> Option<usize> {
    let i = match_comment_lines(kinds, start)?;
    match_blank_lines(kinds, i, true)
}

pub(crate) fn match_file_banner(kinds: &[SyntaxKind], start: usize) -> Option<usize> {
    let i = match_comment_lines(kinds, start)?;
    match_blank_lines(kinds, i, false)
}
