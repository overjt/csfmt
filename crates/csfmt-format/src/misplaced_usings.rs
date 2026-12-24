//! IDE0065 (`csharp_using_directive_placement`) as `dotnet format style` applies it: Roslyn's
//! `MisplacedUsingDirectivesCodeFixProvider`, reproduced on the text with its trivia model.
//!
//! The fix rewrites the whole document:
//!
//! 1. `RemoveFileHeader`: the file banner (comment lines and blank lines at the start of the
//!    file) is taken off the first token.
//! 2. Outside: every namespace (nested ones too) loses its using directives, which keep their
//!    own trivia and go after the compilation unit's usings, without duplicates (the leading
//!    comments of a dropped duplicate go to the next one kept, or to the first member). A
//!    namespace left without usings loses the blank lines at the start of its first member's
//!    trivia (`RemoveLeadingBlankLinesFromFirstMember`).
//!    Inside: only with a single namespace and nothing else at the top level; the
//!    compilation unit's (non-global) usings go first among the namespace's usings, and the
//!    compilation unit loses the blank lines before the namespace when no using is left.
//! 3. `EnsureLeadingBlankLineBeforeFirstMember`: the first member of the container that got
//!    the usings gets a hard `\r\n` (`SyntaxFactory.CarriageReturnLineFeed`) when its leading
//!    trivia does not start with a line break.
//! 4. `AddFileHeader`: the banner goes back before the new first token.
//!
//! The moved directives carry `Formatter.Annotation`: the cleanup formats them, from the
//! token before the first one to the token after each one. Nothing else is formatted, and no
//! trivia is elastic.

use csfmt_config::{FormatOptions, UsingDirectivePlacement};
use csfmt_syntax::{SyntaxKind, SyntaxNode, SyntaxToken, SyntaxTrivia};

use crate::parse_source;

/// The moved document and the byte ranges of the moved directives in it (each from its
/// first token to the start of the token after it, plus one).
pub(crate) fn move_misplaced_usings(source: &str, options: &FormatOptions) -> Option<(String, Vec<(usize, usize)>)> {
    if options.is_rule_disabled("IDE0065", Some("csharp_using_directive_placement")) {
        return None;
    }
    let parse = parse_source(source, options);
    if !parse.ok() {
        return None;
    }
    let root = parse.syntax();
    let mut doc = Doc::new(source, root)?;
    match options.using_directive_placement {
        UsingDirectivePlacement::Preserve => return None,
        UsingDirectivePlacement::OutsideNamespace => doc.move_outside()?,
        UsingDirectivePlacement::InsideNamespace => doc.move_inside()?,
    }
    let (text, mut ranges) = doc.finish();
    let new_parse = parse_source(&text, options);
    let starts: Vec<usize> = new_parse
        .syntax()
        .tokens()
        .filter(|t| t.kind != SyntaxKind::Eof && t.range.start < t.range.end)
        .map(|t| t.range.start)
        .collect();
    for range in &mut ranges {
        let next = starts.partition_point(|&s| s < range.1);
        range.1 = starts.get(next).map_or(text.len() + 1, |&s| s + 1);
    }
    Some((text, ranges))
}

fn is_namespace(node: &SyntaxNode) -> bool {
    matches!(node.kind(), SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration)
}

fn is_global_using(node: &SyntaxNode) -> bool {
    node.first_token().is_some_and(|t| t.text == "global")
}

/// The members of a compilation unit or namespace (not usings, externs, attribute lists or
/// the namespace's name).
fn members(container: &SyntaxNode) -> Vec<&SyntaxNode> {
    let body_start = if is_namespace(container) {
        match container
            .child_tokens()
            .find(|t| matches!(t.kind, SyntaxKind::OpenBrace | SyntaxKind::Semicolon))
        {
            Some(t) => t.range.end,
            None => return Vec::new(),
        }
    } else {
        0
    };
    container
        .child_nodes()
        .filter(|n| {
            n.range().start >= body_start
                && !matches!(
                    n.kind(),
                    SyntaxKind::UsingDirective | SyntaxKind::ExternAliasDirective | SyntaxKind::AttributeList
                )
        })
        .collect()
}

fn usings(container: &SyntaxNode) -> Vec<&SyntaxNode> {
    container.child_nodes().filter(|n| n.kind() == SyntaxKind::UsingDirective).collect()
}

/// A replacement of `source[start..end]` by `pieces`; a piece marked `true` is a directive
/// the fix moved (its output range is formatted).
struct Edit {
    start: usize,
    end: usize,
    pieces: Vec<(String, bool)>,
}

struct Doc<'a> {
    src: &'a str,
    root: &'a SyntaxNode,
    /// End of the file banner (in the first token's leading trivia).
    banner_end: usize,
    edits: Vec<Edit>,
}

impl<'a> Doc<'a> {
    fn new(src: &'a str, root: &'a SyntaxNode) -> Option<Self> {
        let first = root.tokens().next()?;
        let kinds: Vec<SyntaxKind> = first.leading_trivia.iter().map(|t| t.kind).collect();
        let count = crate::organize_imports::match_file_banner(&kinds, 0).unwrap_or(0);
        let banner_end = if count == 0 { 0 } else { first.leading_trivia[count - 1].range.end };
        Some(Doc { src, root, banner_end, edits: Vec::new() })
    }

    fn full_text(&self, node: &SyntaxNode) -> &'a str {
        &self.src[node.range().start..node.range().end]
    }

    /// The leading trivia of `node`'s first token, less the banner when it is the file's
    /// first token.
    fn leading(&self, node: &'a SyntaxNode) -> Vec<&'a SyntaxTrivia> {
        let Some(token) = node.first_token() else {
            return Vec::new();
        };
        token.leading_trivia.iter().filter(|t| t.range.start >= self.banner_end).collect()
    }

    /// `RemoveLeadingBlankLinesFromFirstMember`: drops the leading lines of `member`'s
    /// trivia that hold only whitespace and end with a line break.
    fn remove_leading_blank_lines(&mut self, member: &'a SyntaxNode) {
        let trivia = self.leading(member);
        let mut cut = None;
        let mut line_start = 0;
        for (i, t) in trivia.iter().enumerate() {
            if t.kind == SyntaxKind::EndOfLine {
                if trivia[line_start..i].iter().all(|t| t.kind == SyntaxKind::Whitespace) {
                    cut = Some(i);
                    line_start = i + 1;
                } else {
                    break;
                }
            }
        }
        if let Some(i) = cut {
            self.edits.push(Edit {
                start: trivia[0].range.start,
                end: trivia[i].range.end,
                pieces: Vec::new(),
            });
        }
    }

    /// `EnsureLeadingBlankLineBeforeFirstMember`: the hard `\r\n` to insert before
    /// `member`'s leading trivia when it does not start with a line break.
    fn blank_line_before(&self, member: &'a SyntaxNode) -> &'static str {
        let trivia = self.leading(member);
        if trivia.first().is_some_and(|t| t.kind == SyntaxKind::EndOfLine) { "" } else { "\r\n" }
    }

    /// Where `member`'s (banner-less) leading trivia starts.
    fn member_start(&self, member: &SyntaxNode) -> usize {
        member.range().start.max(if member.range().start == 0 { self.banner_end } else { 0 })
    }

    fn move_outside(&mut self) -> Option<()> {
        let root = self.root;
        let namespaces: Vec<&SyntaxNode> = root.child_nodes().filter(|n| is_namespace(n)).collect();
        let mut collected: Vec<&SyntaxNode> = Vec::new();
        for ns in &namespaces {
            self.remove_usings_from_namespace(ns, &mut collected);
        }
        if collected.is_empty() {
            return None;
        }
        if collected.iter().any(|u| has_directive(u)) {
            return None;
        }
        // `RemoveDuplicateUsings`.
        let existing = usings(root);
        let mut seen: Vec<String> = existing.iter().map(|u| tokens_key(u)).collect();
        let mut kept: Vec<String> = Vec::new();
        let mut orphaned = String::new();
        for u in collected {
            let key = tokens_key(u);
            if seen.contains(&key) {
                let leading = self.leading(u);
                if leading.iter().any(|t| !matches!(t.kind, SyntaxKind::Whitespace | SyntaxKind::EndOfLine)) {
                    orphaned.push_str(&trivia_text(self.src, &leading));
                }
            } else {
                seen.push(key);
                let mut text = std::mem::take(&mut orphaned);
                text.push_str(self.full_text(u));
                kept.push(text);
            }
        }
        // Insert after the compilation unit's usings (and externs), before attribute lists
        // and members.
        let first_member = members(root).into_iter().next();
        let insert_before = root
            .child_nodes()
            .find(|n| !matches!(n.kind(), SyntaxKind::UsingDirective | SyntaxKind::ExternAliasDirective));
        let insert_before = insert_before?;
        let new_first_token = insert_before.range().start == 0;
        let insert_at = if new_first_token { self.banner_end } else { insert_before.range().start };
        let mut pieces: Vec<(String, bool)> = Vec::new();
        if new_first_token && self.banner_end > 0 {
            // `AddFileHeader`: the banner goes before the new first token (a moved using).
            pieces.push((self.src[..self.banner_end].to_string(), false));
        }
        for text in kept {
            pieces.push((text, true));
        }
        let mut member_prefix = String::new();
        if let Some(member) = first_member {
            member_prefix.push_str(&orphaned);
            member_prefix.push_str(self.blank_line_before(member));
            let at = self.member_start(member);
            if at == insert_at {
                pieces.push((member_prefix.clone(), false));
                member_prefix.clear();
            } else if !member_prefix.is_empty() {
                self.edits.push(Edit { start: at, end: at, pieces: vec![(member_prefix.clone(), false)] });
            }
        }
        self.edits.push(Edit {
            start: if new_first_token { 0 } else { insert_at },
            end: insert_at,
            pieces,
        });
        Some(())
    }

    /// `RemoveUsingsFromNamespace`, recursively: collects the usings (outer first) and
    /// removes them, then the blank lines before the first member.
    fn remove_usings_from_namespace(&mut self, ns: &'a SyntaxNode, collected: &mut Vec<&'a SyntaxNode>) {
        let own = usings(ns);
        let nested: Vec<&SyntaxNode> = members(ns).into_iter().filter(|n| is_namespace(n)).collect();
        for u in &own {
            self.edits.push(Edit { start: u.range().start, end: u.range().end, pieces: Vec::new() });
            collected.push(u);
        }
        for inner in nested {
            self.remove_usings_from_namespace(inner, collected);
        }
        if let Some(first) = members(ns).into_iter().next() {
            self.remove_leading_blank_lines(first);
        }
    }

    fn move_inside(&mut self) -> Option<()> {
        let root = self.root;
        // The analyzer reports nothing when the compilation unit holds anything but usings
        // and namespaces; the fix needs a single namespace, not nested, and no attributes.
        if root.child_nodes().any(|n| n.kind() != SyntaxKind::UsingDirective && !is_namespace(n)) {
            return None;
        }
        let namespaces: Vec<&SyntaxNode> = root.child_nodes().filter(|n| is_namespace(n)).collect();
        if namespaces.len() != 1 {
            return None;
        }
        let ns = namespaces[0];
        if ns.descendants().any(|d| !std::ptr::eq(d, ns) && is_namespace(d)) {
            return None;
        }
        let all = usings(root);
        let to_move: Vec<&SyntaxNode> = all.iter().copied().filter(|u| !is_global_using(u)).collect();
        if to_move.is_empty() || to_move.iter().any(|u| has_directive(u)) {
            return None;
        }
        for u in &to_move {
            let start = if u.range().start == 0 { self.banner_end } else { u.range().start };
            self.edits.push(Edit { start, end: u.range().end, pieces: Vec::new() });
        }
        if to_move.len() == all.len() {
            self.remove_leading_blank_lines(ns);
        }
        let kept: Vec<String> = to_move
            .iter()
            .map(|u| {
                let start = if u.range().start == 0 { self.banner_end } else { u.range().start };
                self.src[start..u.range().end].to_string()
            })
            .collect();
        // The usings go first among the namespace's usings (after its externs).
        let ns_usings = usings(ns);
        let first_member = members(ns).into_iter().next();
        let insert_at = match (ns_usings.first(), first_member) {
            (Some(u), _) => u.range().start,
            (None, Some(m)) => m.range().start,
            (None, None) => ns.last_token().map(|t| t.full_range().start)?,
        };
        let mut pieces: Vec<(String, bool)> = kept.into_iter().map(|text| (text, true)).collect();
        if let Some(member) = first_member {
            let prefix = self.blank_line_before(member);
            if member.range().start == insert_at {
                pieces.push((prefix.to_string(), false));
            } else if !prefix.is_empty() {
                let at = member.range().start;
                self.edits.push(Edit { start: at, end: at, pieces: vec![(prefix.to_string(), false)] });
            }
        }
        self.edits.push(Edit { start: insert_at, end: insert_at, pieces });
        Some(())
    }

    /// Applies the edits; returns the text and the ranges of the moved directives.
    fn finish(mut self) -> (String, Vec<(usize, usize)>) {
        self.edits.sort_by_key(|e| (e.start, e.end));
        let mut out = String::with_capacity(self.src.len() + 16);
        let mut ranges = Vec::new();
        let mut pos = 0;
        for edit in &self.edits {
            if edit.start < pos {
                continue;
            }
            out.push_str(&self.src[pos..edit.start]);
            for (text, moved) in &edit.pieces {
                if *moved {
                    let lead = text.len() - text.trim_start().len();
                    let start = out.len() + lead;
                    out.push_str(text);
                    let end = out.trim_end().len();
                    ranges.push((start, end));
                } else {
                    out.push_str(text);
                }
            }
            pos = edit.end;
        }
        out.push_str(&self.src[pos..]);
        (out, ranges)
    }
}

/// The directive's tokens, for `IsEquivalentTo` (trivia ignored).
fn tokens_key(node: &SyntaxNode) -> String {
    node.tokens().map(|t| t.text.as_str()).collect::<Vec<_>>().join(" ")
}

/// A conditional directive (`#if`, `#elif`, `#else`, `#endif`) in the directive's trivia:
/// moving it would unbalance the conditional, so csfmt leaves such a file alone. Other
/// directives (`#region`, `#pragma`) move with the trivia, as in Roslyn.
fn has_directive(node: &SyntaxNode) -> bool {
    node.tokens().any(|t: &SyntaxToken| {
        t.leading_trivia.iter().chain(&t.trailing_trivia).any(|tr| {
            tr.kind == SyntaxKind::PreprocessorDirective && {
                let d = tr.text.trim_start().trim_start_matches('#').trim_start();
                ["if", "elif", "else", "endif"].iter().any(|k| {
                    d.strip_prefix(k).is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric()))
                })
            }
        })
    })
}

fn trivia_text(src: &str, trivia: &[&SyntaxTrivia]) -> String {
    match (trivia.first(), trivia.last()) {
        (Some(first), Some(last)) => src[first.range.start..last.range.end].to_string(),
        _ => String::new(),
    }
}
