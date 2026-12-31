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
//! Before moving, `ExpandUsingDirectivesAsync` expands each directive's name so that it
//! keeps its meaning in the new place (and the duplicates are found on the expanded
//! names): a name a using binds inside `namespace A.B` (`A.B.X`, then `A.X`, then `X`)
//! is qualified when moved out, and a name that would bind to something else inside the
//! namespace gets `global::` when moved in. csfmt knows the namespaces and types the file
//! itself declares. Moving out, a name csfmt can neither find in the file nor tell is global
//! (`using Internal;` for `N.Internal` declared in another file) is looked up in what the
//! project declares and references ([`FormatOptions::project_names`]); when that is not known
//! or does not settle it, the name may stop resolving: the file's usings stay.
//!
//! The moved directives carry `Formatter.Annotation`: the cleanup formats them, from the
//! token before the first one to the token after each one. Nothing else is formatted, and no
//! trivia is elastic.

use csfmt_config::{FormatOptions, NameBinding, ProjectNames, UsingDirectivePlacement};
use std::collections::HashSet;

use csfmt_syntax::{SyntaxElement, SyntaxKind, SyntaxNode, SyntaxToken, SyntaxTrivia};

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
    let mut doc = Doc::new(source, root, options.project_names.as_deref())?;
    match options.using_directive_placement {
        UsingDirectivePlacement::Preserve => return None,
        UsingDirectivePlacement::OutsideNamespace => doc.move_outside(false)?,
        UsingDirectivePlacement::OutsideNamespaceIgnoringAliases => doc.move_outside(true)?,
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

/// Whether IDE0065 would move usings of `source` out of a namespace but for a name the file does
/// not explain, so that it needs [`FormatOptions::project_names`].
pub(crate) fn needs_project_names(source: &str, options: &FormatOptions) -> bool {
    let ignoring_aliases = match options.using_directive_placement {
        UsingDirectivePlacement::OutsideNamespace => false,
        UsingDirectivePlacement::OutsideNamespaceIgnoringAliases => true,
        UsingDirectivePlacement::Preserve | UsingDirectivePlacement::InsideNamespace => return false,
    };
    if options.is_rule_disabled("IDE0065", Some("csharp_using_directive_placement"))
        || !source.find("namespace").is_some_and(|at| source[at..].contains("using"))
    {
        return false;
    }
    let parse = parse_source(source, options);
    if !parse.ok() {
        return false;
    }
    let Some(mut doc) = Doc::new(source, parse.syntax(), None) else {
        return false;
    };
    let collected = doc.take_usings_from_namespaces(ignoring_aliases);
    collected.iter().any(|(u, from)| !doc.resolves_outside(u, from))
}

/// Adds the namespaces and namespace-level types `source` declares to `names`: as the project's
/// own, or as those of a referenced project. `None` when the source has syntax errors.
pub(crate) fn add_declared_names(source: &str, options: &FormatOptions, own: bool, names: &mut ProjectNames) -> Option<()> {
    let parse = parse_source(source, options);
    if !parse.ok() {
        return None;
    }
    visit_declarations(parse.syntax(), "", &mut |name, node| {
        let visible = node.is_none_or(|node| {
            let has = |text: &str| node.child_tokens().any(|t| t.text == text);
            let generic = node.child_nodes().any(|n| n.kind() == SyntaxKind::TypeParameterList);
            !generic && if own { !has("file") } else { has("public") }
        });
        let set = match (visible, own) {
            (false, _) => &mut names.uncertain,
            (true, true) => &mut names.own,
            (true, false) => &mut names.referenced,
        };
        set.insert(name);
    });
    Some(())
}

fn is_namespace(node: &SyntaxNode) -> bool {
    matches!(node.kind(), SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration)
}

/// `using A = B;`.
fn is_alias(node: &SyntaxNode) -> bool {
    node.tokens().any(|t| t.text == "=")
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
    /// The namespaces (with every prefix) and the namespace-level types the file declares,
    /// by full name.
    declared: HashSet<String>,
    /// Names that are global namespaces: the first identifier of each compilation-unit
    /// using (bound at the top level), the root of each top-level namespace declaration,
    /// and `System` and `Microsoft`, which the BCL declares in every compilation.
    global_roots: HashSet<String>,
    /// What the project declares and references.
    project: Option<&'a ProjectNames>,
}

impl<'a> Doc<'a> {
    fn new(src: &'a str, root: &'a SyntaxNode, project: Option<&'a ProjectNames>) -> Option<Self> {
        let first = root.tokens().next()?;
        let kinds: Vec<SyntaxKind> = first.leading_trivia.iter().map(|t| t.kind).collect();
        let count = crate::organize_imports::match_file_banner(&kinds, 0).unwrap_or(0);
        let banner_end = if count == 0 { 0 } else { first.leading_trivia[count - 1].range.end };
        let mut declared = HashSet::new();
        visit_declarations(root, "", &mut |name, node| {
            if node.is_none() || name.contains('.') {
                declared.insert(name);
            }
        });
        let mut global_roots: HashSet<String> = ["System", "Microsoft"].map(str::to_string).into();
        for u in usings(root) {
            let tokens: Vec<&SyntaxToken> = u.tokens().collect();
            if let Some(i) = name_head(&tokens) {
                global_roots.insert(tokens[i].text.clone());
            }
        }
        for ns in root.child_nodes().filter(|n| is_namespace(n)) {
            let name = namespace_name(ns);
            global_roots.insert(name.split('.').next().unwrap_or_default().to_string());
        }
        Some(Doc { src, root, banner_end, edits: Vec::new(), declared, global_roots, project })
    }

    /// What `name`, used inside namespace `from`, binds to.
    fn bind(&self, name: &str, from: &str) -> NameBinding {
        let binding = match self.project {
            Some(project) => project.bind(name, from),
            None => prefixes(from)
                .find(|p| self.declared.contains(&format!("{p}.{name}")))
                .map_or(NameBinding::Unknown, |p| NameBinding::Within(p.to_string())),
        };
        let uncertain = |p: &str| self.project.is_some_and(|project| {
            let full = format!("{p}.{name}");
            project.uncertain.contains(&full) || project.referenced.contains(&full)
        });
        if binding == NameBinding::Unknown && self.global_roots.contains(name) && !prefixes(from).any(uncertain) {
            return NameBinding::Global;
        }
        binding
    }

    /// Whether csfmt can tell what each name of `using` binds to once it is moved out of
    /// namespace `from`: the first identifier is declared under a prefix of `from` (and gets
    /// qualified) or is a global name; every other name that starts in the target (generic
    /// arguments, tuple elements) is a global name not declared under a prefix. Anything else
    /// may be declared under the namespace where csfmt does not see it (`using Internal;`
    /// inside `namespace FluentValidation`), or bind through the compilation unit's usings (an
    /// alias' `List<int>`), and Roslyn would write it another way, which csfmt cannot know.
    fn resolves_outside(&self, using: &SyntaxNode, from: &str) -> bool {
        let tokens: Vec<&SyntaxToken> = using.tokens().collect();
        let Some(start) = name_start(&tokens) else { return true };
        let head = name_head(&tokens);
        tokens.iter().enumerate().skip(start).all(|(i, t)| {
            let starts_name = t.kind == SyntaxKind::Identifier
                && !matches!(tokens[i - 1].text.as_str(), "." | "::")
                && tokens.get(i + 1).is_none_or(|n| n.text != "::");
            if !starts_name {
                return true;
            }
            match self.bind(&t.text, from) {
                NameBinding::Within(_) => head == Some(i),
                NameBinding::Global => true,
                NameBinding::Unknown => false,
            }
        })
    }

    /// The using's text from `start`, with its name expanded for its new place, and the
    /// key `RemoveDuplicateUsings` compares (the expanded tokens).
    ///
    /// Moving out of namespace `from`: the first identifier of the name binds to `P.X` for
    /// the longest prefix `P` of `from` that declares `X`, and is written so. Moving into
    /// namespace `into`: `global::` is added when a prefix of `into` declares `X`.
    fn expanded(&self, using: &SyntaxNode, start: usize, from: Option<&str>, into: Option<&str>) -> (String, String) {
        let tokens: Vec<&SyntaxToken> = using.tokens().collect();
        let mut text = self.src[start..using.range().end].to_string();
        let mut key: Vec<String> = tokens.iter().map(|t| t.text.clone()).collect();
        if let Some(i) = name_head(&tokens) {
            let head = &tokens[i];
            let replacement = match (from, into) {
                (Some(from), _) => match self.bind(&head.text, from) {
                    NameBinding::Within(p) => Some(format!("{p}.{}", head.text)),
                    NameBinding::Global | NameBinding::Unknown => None,
                },
                (_, Some(into)) => prefixes(into)
                    .any(|p| self.declared.contains(&format!("{p}.{}", head.text)))
                    .then(|| format!("global::{}", head.text)),
                _ => None,
            };
            if let Some(replacement) = replacement {
                let at = head.range.start - start;
                text.replace_range(at..at + head.text.len(), &replacement);
                key[i] = replacement.replace("::", " :: ").replace('.', " . ");
            }
        }
        (text, key.join(" "))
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

    /// Removes the usings of every namespace; returns them, each with its namespace.
    fn take_usings_from_namespaces(&mut self, ignoring_aliases: bool) -> Vec<(&'a SyntaxNode, String)> {
        let mut collected = Vec::new();
        for ns in self.root.child_nodes().filter(|n| is_namespace(n)) {
            self.remove_usings_from_namespace(ns, "", ignoring_aliases, &mut collected);
        }
        collected
    }

    /// `MoveUsingsOutsideNamespaces`; with `ignoring_aliases`, the using aliases stay.
    fn move_outside(&mut self, ignoring_aliases: bool) -> Option<()> {
        let root = self.root;
        let collected = self.take_usings_from_namespaces(ignoring_aliases);
        if collected.is_empty() {
            return None;
        }
        if collected.iter().any(|(u, _)| has_directive(u)) {
            return None;
        }
        if collected.iter().any(|(u, from)| !self.resolves_outside(u, from)) {
            return None;
        }
        // `RemoveDuplicateUsings`, on the expanded names.
        let existing = usings(root);
        let mut seen: Vec<String> = existing.iter().map(|u| tokens_key(u)).collect();
        let mut kept: Vec<String> = Vec::new();
        let mut orphaned = String::new();
        for (u, from) in collected {
            let (expanded, key) = self.expanded(u, u.range().start, Some(&from), None);
            if seen.contains(&key) {
                let leading = self.leading(u);
                if leading.iter().any(|t| !matches!(t.kind, SyntaxKind::Whitespace | SyntaxKind::EndOfLine)) {
                    orphaned.push_str(&trivia_text(self.src, &leading));
                }
            } else {
                seen.push(key);
                let mut text = std::mem::take(&mut orphaned);
                text.push_str(&expanded);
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
    fn remove_usings_from_namespace(
        &mut self,
        ns: &'a SyntaxNode,
        outer: &str,
        ignoring_aliases: bool,
        collected: &mut Vec<(&'a SyntaxNode, String)>,
    ) {
        let name = join_name(outer, &namespace_name(ns));
        let (own, aliases): (Vec<&SyntaxNode>, Vec<&SyntaxNode>) =
            usings(ns).into_iter().partition(|u| !ignoring_aliases || !is_alias(u));
        let nested: Vec<&SyntaxNode> = members(ns).into_iter().filter(|n| is_namespace(n)).collect();
        for u in &own {
            self.edits.push(Edit { start: u.range().start, end: u.range().end, pieces: Vec::new() });
            collected.push((u, name.clone()));
        }
        for inner in nested {
            self.remove_usings_from_namespace(inner, &name, ignoring_aliases, collected);
        }
        if aliases.is_empty()
            && let Some(first) = members(ns).into_iter().next()
        {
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
        let into = namespace_name(ns);
        let kept: Vec<String> = to_move
            .iter()
            .map(|u| {
                let start = if u.range().start == 0 { self.banner_end } else { u.range().start };
                self.expanded(u, start, None, Some(&into)).0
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

/// The dotted name of a namespace declaration.
fn namespace_name(ns: &SyntaxNode) -> String {
    let mut name = String::new();
    for t in ns.tokens().skip_while(|t| !t.is_keyword("namespace")).skip(1) {
        if matches!(t.kind, SyntaxKind::OpenBrace | SyntaxKind::Semicolon) {
            break;
        }
        name.push_str(&t.text);
    }
    name
}

fn join_name(outer: &str, inner: &str) -> String {
    if outer.is_empty() { inner.to_string() } else { format!("{outer}.{inner}") }
}

/// `A.B.C`, `A.B`, `A`: the namespaces a name is looked up in, innermost first.
fn prefixes(name: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(name), |n| n.rfind('.').map(|i| &n[..i])).filter(|n| !n.is_empty())
}

/// Calls `visit` with the full name of each namespace the file declares (and its prefixes), and
/// with that of each type outside other types and its declaration.
fn visit_declarations(container: &SyntaxNode, outer: &str, visit: &mut impl FnMut(String, Option<&SyntaxNode>)) {
    for node in container.child_nodes() {
        if is_namespace(node) {
            let name = join_name(outer, &namespace_name(node));
            for prefix in prefixes(&name) {
                visit(prefix.to_string(), None);
            }
            visit_declarations(node, &name, visit);
        } else if let Some(name) = declared_type_name(node) {
            visit(join_name(outer, name), Some(node));
        }
    }
}

/// The name of a class, struct, record, interface, enum or delegate declaration.
fn declared_type_name(node: &SyntaxNode) -> Option<&str> {
    let tokens = node.children().iter().filter_map(SyntaxElement::as_token);
    match node.kind() {
        SyntaxKind::ClassDeclaration
        | SyntaxKind::StructDeclaration
        | SyntaxKind::UnionDeclaration
        | SyntaxKind::RecordDeclaration
        | SyntaxKind::InterfaceDeclaration
        | SyntaxKind::EnumDeclaration => {
            let mut after_keyword = false;
            for t in tokens {
                if ["class", "struct", "record", "interface", "enum"].iter().any(|k| t.is_keyword(k)) {
                    after_keyword = true;
                } else if after_keyword && t.kind == SyntaxKind::Identifier {
                    return Some(&t.text);
                }
            }
            None
        }
        SyntaxKind::DelegateDeclaration => {
            let children = node.children();
            let end = children
                .iter()
                .position(|c| matches!(c.kind(), SyntaxKind::TypeParameterList | SyntaxKind::ParameterList))?;
            children[..end].iter().rev().find_map(SyntaxElement::as_token).filter(|t| t.kind == SyntaxKind::Identifier).map(|t| t.text.as_str())
        }
        _ => None,
    }
}

/// The index of the directive's first name token (after `using`, `static` or the alias'
/// `=`).
fn name_start(tokens: &[&SyntaxToken]) -> Option<usize> {
    let start = tokens.iter().position(|t| t.text == "=").map_or_else(
        || tokens.iter().position(|t| t.is_keyword("using")).map(|i| i + 1),
        |i| Some(i + 1),
    )?;
    Some(if tokens.get(start).is_some_and(|t| t.is_keyword("static")) { start + 1 } else { start })
}

/// The index of the first identifier of the directive's name (after `using`, `static` or
/// the alias' `=`); `None` when the name starts with `global::`.
fn name_head(tokens: &[&SyntaxToken]) -> Option<usize> {
    let start = name_start(tokens)?;
    let head = tokens.get(start)?;
    if head.kind != SyntaxKind::Identifier || tokens.get(start + 1).is_some_and(|t| t.text == "::") {
        return None;
    }
    Some(start)
}
