use std::collections::HashSet;

use csfmt_syntax::{SyntaxElement, SyntaxKind, SyntaxNode, TextRange, parse};

use crate::index::{
    SourceFile, UsingDirectiveInfo, UsingKind, WorkspaceIndex, is_ident_like_token,
    simplify_type_name, strip_verbatim_prefix,
};

const MAX_INTERPOLATION_PARSE_DEPTH: usize = 4;

/// A `using` directive determined to be unused in a C# source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnusedUsing {
    /// Target namespace or type/alias target from the directive.
    pub namespace: String,
    pub range: TextRange,
    /// 1-indexed line number.
    pub line: usize,
    /// 1-indexed column number.
    pub column: usize,
    pub directive_text: String,
    /// `true` when the target namespace/type is indexed in workspace `.cs` files or loaded `.dll` assemblies
    /// (or when the directive is a file-local alias). `false` for unknown external namespaces not loaded in the index.
    pub confident: bool,
}

#[derive(Debug, Default)]
struct FileUsages {
    /// Identifiers that can resolve via `using` / `using static` / alias (not RHS of `.`, not declaration names).
    standalone_identifiers: HashSet<String>,
    /// Attribute names (both raw `Foo` and `FooAttribute`).
    attribute_names: HashSet<String>,
    /// Member names appearing on the RHS of `.`, `?.`, or `->` (for extension method detection).
    member_access_names: HashSet<String>,
    /// Leftmost identifiers of qualified names or member accesses (for sub-namespace qualification detection).
    qualified_prefixes: HashSet<String>,
}

impl FileUsages {
    fn extend(&mut self, other: FileUsages) {
        self.standalone_identifiers
            .extend(other.standalone_identifiers);
        self.attribute_names.extend(other.attribute_names);
        self.member_access_names.extend(other.member_access_names);
        self.qualified_prefixes.extend(other.qualified_prefixes);
    }
}

impl WorkspaceIndex {
    /// Detects unused `using` directives in `uri`, combining workspace `.cs` symbols and loaded `.dll` metadata.
    ///
    /// Directives inside `#if ... #endif` conditional compilation blocks are never flagged as unused,
    /// since their usages may reside in another conditional branch.
    pub fn unused_usings(&self, uri: &str) -> Vec<UnusedUsing> {
        let Some(file) = self.files.get(uri) else {
            return Vec::new();
        };
        if file.usings.is_empty() {
            return Vec::new();
        }

        let file_usages = collect_file_usages(file);
        let has_global_usings = file.usings.iter().any(|u| u.is_global);
        let workspace_usages = if has_global_usings {
            let mut all = FileUsages::default();
            for other in self.files.values() {
                all.extend(collect_file_usages(other));
            }
            Some(all)
        } else {
            None
        };

        let mut seen_directives: HashSet<(String, String, bool)> = HashSet::new();
        let mut unused = Vec::new();

        for directive in &file.usings {
            // Never flag `using` directives guarded by `#if` / `#elif` / `#else` / `#endif`.
            if file.is_in_conditional_block(directive.range) {
                continue;
            }

            let dedup_key = (
                directive.enclosing_namespace.clone(),
                directive_dedup_key(directive),
                directive.is_global,
            );
            if !seen_directives.insert(dedup_key) {
                // Exact duplicate using directive in the same scope is always unused.
                unused.push(UnusedUsing {
                    namespace: directive.target.clone(),
                    range: directive.range,
                    line: directive.line,
                    column: directive.column,
                    directive_text: directive.directive_text.clone(),
                    confident: true,
                });
                continue;
            }

            let usages = if directive.is_global {
                workspace_usages.as_ref().unwrap_or(&file_usages)
            } else {
                &file_usages
            };

            let (is_used, confident) = self.evaluate_using_directive(directive, usages);
            if !is_used {
                unused.push(UnusedUsing {
                    namespace: directive.target.clone(),
                    range: directive.range,
                    line: directive.line,
                    column: directive.column,
                    directive_text: directive.directive_text.clone(),
                    confident,
                });
            }
        }

        unused
    }

    /// Safely removes unused `using` directives from `uri`, returning `(updated_source, removed_count)`.
    ///
    /// Returns `None` if `uri` is not indexed. Otherwise returns `Some((new_source, count))` removing
    /// ONLY directives where `confident == true` and that are NOT inside `#if`/`#else`/`#endif` blocks.
    /// Removes whole lines cleanly without leaving extra double blank lines or deleting file header comments.
    pub fn remove_unused_usings(&self, uri: &str) -> Option<(String, usize)> {
        let file = self.files.get(uri)?;
        let removable: Vec<UnusedUsing> = self
            .unused_usings(uri)
            .into_iter()
            .filter(|u| u.confident && !file.is_in_conditional_block(u.range))
            .collect();

        if removable.is_empty() {
            return Some((file.source.clone(), 0));
        }

        let removed_count = removable.len();
        let source = file.source.as_str();
        let line_index = &file.line_index;
        let total_lines = line_index.line_count();

        let mut deleted_lines: HashSet<usize> = HashSet::new();
        let mut inline_removals: Vec<(usize, TextRange)> = Vec::new();

        for item in &removable {
            let start_line = line_index.line_col(item.range.start).line;
            let end_offset = item.range.end.saturating_sub(1).max(item.range.start);
            let end_line = line_index.line_col(end_offset).line;

            if can_delete_whole_lines(source, line_index, start_line, end_line, item.range) {
                for line_idx in start_line..=end_line {
                    deleted_lines.insert(line_idx);
                }
            } else {
                inline_removals.push((start_line, item.range));
            }
        }

        // Clean up extra blank lines adjacent to contiguous deleted-line runs.
        if !deleted_lines.is_empty() {
            cleanup_adjacent_blank_lines(source, line_index, total_lines, &mut deleted_lines);
        }

        let mut out = String::with_capacity(source.len());
        let had_bom = source.starts_with('\u{FEFF}');
        if had_bom && deleted_lines.contains(&0) {
            out.push('\u{FEFF}');
        }

        for line_idx in 0..total_lines {
            if deleted_lines.contains(&line_idx) {
                continue;
            }
            let Some(line_range) = line_index.line_range(line_idx) else {
                continue;
            };
            if line_range.is_empty() {
                continue;
            }

            let mut line_spans: Vec<TextRange> = inline_removals
                .iter()
                .filter(|(l, _)| *l == line_idx)
                .map(|(_, r)| *r)
                .collect();

            if line_spans.is_empty() {
                out.push_str(&source[line_range.start..line_range.end]);
            } else {
                line_spans.sort_by_key(|r| r.start);
                let mut cursor = line_range.start;
                for span in line_spans {
                    let s = span.start.clamp(cursor, line_range.end);
                    let mut e = span.end.clamp(s, line_range.end);
                    // Swallow a single trailing space when removing an inline directive sharing a line.
                    if e < line_range.end && source.as_bytes()[e] == b' ' {
                        e += 1;
                    }
                    out.push_str(&source[cursor..s]);
                    cursor = e;
                }
                out.push_str(&source[cursor..line_range.end]);
            }
        }

        Some((out, removed_count))
    }

    /// Evaluates `(is_used, confident)` for a single `UsingDirectiveInfo`.
    fn evaluate_using_directive(
        &self,
        directive: &UsingDirectiveInfo,
        usages: &FileUsages,
    ) -> (bool, bool) {
        match &directive.kind {
            UsingKind::Alias { alias } => {
                let normalized = strip_verbatim_prefix(alias);
                let used = usages.standalone_identifiers.contains(normalized)
                    || usages.attribute_names.contains(normalized);
                (used, true)
            }
            UsingKind::Static => self.evaluate_static_using(&directive.target, usages),
            UsingKind::Namespace => self.evaluate_namespace_using(&directive.target, usages),
        }
    }

    fn evaluate_static_using(&self, target: &str, usages: &FileUsages) -> (bool, bool) {
        let (target_full, target_short) = simplify_type_name(target);
        let mut found_type = false;

        // 1. Check workspace `.cs` types & their static members / enum members / nested types
        //    (including across all `partial` parts via `members_of_type`).
        let mut checked_qnames: HashSet<&str> = HashSet::new();
        for file in self.files.values() {
            for sym in &file.symbols {
                if sym.kind.is_type()
                    && (sym.qualified_name == target_full || sym.name == target_short)
                {
                    found_type = true;
                    let container_qname = sym.qualified_name.as_str();
                    if !checked_qnames.insert(container_qname) {
                        continue;
                    }
                    for member in self.members_of_type(container_qname) {
                        if (member.is_static || member.kind.is_type())
                            && is_identifier_used(&member.name, usages)
                        {
                            return (true, true);
                        }
                    }
                }
            }
        }

        // 2. Check loaded `.dll` assemblies.
        for asm in &self.assemblies {
            if let Some(ty) = asm.find_type(&target_full) {
                found_type = true;
                for m in &ty.methods {
                    if m.is_static && is_identifier_used(&m.name, usages) {
                        return (true, true);
                    }
                }
                for f in &ty.fields {
                    if f.is_static && is_identifier_used(&f.name, usages) {
                        return (true, true);
                    }
                }
                // Check nested types inside the static target type.
                let nested_prefix = format!("{}+", ty.full_name);
                for other_ty in &asm.types {
                    if other_ty.full_name.starts_with(&nested_prefix)
                        && is_type_name_used(&other_ty.name, usages)
                    {
                        return (true, true);
                    }
                }
            }
        }

        (false, found_type)
    }

    fn evaluate_namespace_using(&self, namespace: &str, usages: &FileUsages) -> (bool, bool) {
        let is_indexed = self.is_namespace_indexed(namespace);

        // 1. Any type declared in `namespace` (from `.cs` or `.dll`) referenced in the file.
        for ty in self.types_in_namespace(namespace) {
            if is_type_name_used(&ty.name, usages) {
                return (true, true);
            }
        }

        // 2. Any extension method exported in `namespace` (from `.cs` or `.dll`) invoked/accessed via `.Method`.
        for ext in self.extension_methods_in_namespace(namespace) {
            if usages.member_access_names.contains(&ext.method_name) {
                return (true, true);
            }
        }

        // 3. Any direct sub-namespace prefix (e.g. `using System;` with `Collections.Generic.List<int>`).
        for prefix in &usages.qualified_prefixes {
            if self.has_sub_namespace_child(namespace, prefix) {
                return (true, true);
            }
        }

        (false, is_indexed)
    }
}

// =============================================================================
// Line-removal & blank-line cleanup helpers
// =============================================================================

fn can_delete_whole_lines(
    source: &str,
    line_index: &csfmt_syntax::LineIndex,
    start_line: usize,
    end_line: usize,
    range: TextRange,
) -> bool {
    let Some(first_range) = line_index.line_range(start_line) else {
        return false;
    };
    let Some(last_range) = line_index.line_range(end_line) else {
        return false;
    };

    // Prefix on `start_line` before `range.start` must be only horizontal whitespace (and optional BOM).
    let prefix = &source[first_range.start..range.start];
    if !prefix
        .chars()
        .all(|c| c == '\u{FEFF}' || (c.is_whitespace() && c != '\n' && c != '\r'))
    {
        return false;
    }

    // Suffix on `end_line` after `range.end` (before EOL) must be only whitespace and optional trailing comment.
    let raw_suffix = &source[range.end..last_range.end];
    let suffix_no_eol = raw_suffix.trim_end_matches(['\r', '\n']);
    let trimmed = suffix_no_eol.trim();
    if trimmed.is_empty() || trimmed.starts_with("//") {
        return true;
    }
    if let Some(rest) = trimmed.strip_prefix("/*")
        && let Some(end_idx) = rest.find("*/")
    {
        return rest[end_idx + 2..].trim().is_empty();
    }
    false
}

fn is_blank_line(source: &str, line_index: &csfmt_syntax::LineIndex, line_idx: usize) -> bool {
    let Some(r) = line_index.line_range(line_idx) else {
        return false;
    };
    if r.is_empty() {
        return false;
    }
    source[r.start..r.end]
        .chars()
        .all(|c| c == '\u{FEFF}' || c.is_whitespace())
}

fn line_trimmed_text<'a>(
    source: &'a str,
    line_index: &csfmt_syntax::LineIndex,
    line_idx: usize,
) -> &'a str {
    let Some(r) = line_index.line_range(line_idx) else {
        return "";
    };
    source[r.start..r.end].trim()
}

fn cleanup_adjacent_blank_lines(
    source: &str,
    line_index: &csfmt_syntax::LineIndex,
    total_lines: usize,
    deleted_lines: &mut HashSet<usize>,
) {
    // Effective last real line (skip trailing empty EOF sentinel if source ends with newline).
    let effective_lines = if total_lines > 0
        && line_index
            .line_range(total_lines - 1)
            .is_some_and(TextRange::is_empty)
    {
        total_lines - 1
    } else {
        total_lines
    };

    let mut sorted: Vec<usize> = deleted_lines.iter().copied().collect();
    sorted.sort_unstable();

    // Group into contiguous deleted runs `[run_start..=run_end]`.
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for line_idx in sorted {
        if let Some(last) = runs.last_mut()
            && line_idx == last.1 + 1
        {
            last.1 = line_idx;
        } else {
            runs.push((line_idx, line_idx));
        }
    }

    for (run_start, run_end) in runs {
        let has_non_blank_before = (0..run_start)
            .any(|l| !deleted_lines.contains(&l) && !is_blank_line(source, line_index, l));

        let prev_surviving = (0..run_start)
            .rev()
            .find(|l| !deleted_lines.contains(l));
        let next_surviving = ((run_end + 1)..effective_lines)
            .find(|l| !deleted_lines.contains(l));

        if !has_non_blank_before {
            // Deleted from the very top of the file: trim leading blank lines immediately below.
            if let Some(mut cur) = next_surviving {
                while cur < effective_lines
                    && !deleted_lines.contains(&cur)
                    && is_blank_line(source, line_index, cur)
                {
                    deleted_lines.insert(cur);
                    cur += 1;
                }
            }
            continue;
        }

        let Some(prev) = prev_surviving else {
            continue;
        };
        let Some(next) = next_surviving else {
            continue;
        };

        if is_blank_line(source, line_index, prev) && is_blank_line(source, line_index, next) {
            // Two blank lines became adjacent across the removed block -> collapse to one.
            let mut cur = next;
            while cur < effective_lines
                && !deleted_lines.contains(&cur)
                && is_blank_line(source, line_index, cur)
            {
                deleted_lines.insert(cur);
                cur += 1;
            }
        } else if line_trimmed_text(source, line_index, prev).ends_with('{')
            && is_blank_line(source, line_index, next)
        {
            // Removed namespace-scoped usings immediately after `{` -> remove orphaned separator blank line.
            deleted_lines.insert(next);
        }
    }
}

// =============================================================================
// Usage collection (CST + XML doc `cref` + interpolated strings)
// =============================================================================

fn directive_dedup_key(d: &UsingDirectiveInfo) -> String {
    match &d.kind {
        UsingKind::Namespace => format!("ns:{}", d.target),
        UsingKind::Static => format!("static:{}", d.target),
        UsingKind::Alias { alias } => format!("alias:{alias}={}", d.target),
    }
}

fn is_identifier_used(name: &str, usages: &FileUsages) -> bool {
    let clean = strip_verbatim_prefix(name);
    usages.standalone_identifiers.contains(clean) || usages.attribute_names.contains(clean)
}

fn is_type_name_used(type_name: &str, usages: &FileUsages) -> bool {
    let clean = strip_verbatim_prefix(type_name);
    if usages.standalone_identifiers.contains(clean) || usages.attribute_names.contains(clean) {
        return true;
    }
    if let Some(short_attr) = clean.strip_suffix("Attribute")
        && !short_attr.is_empty()
        && usages.attribute_names.contains(short_attr)
    {
        return true;
    }
    false
}

fn collect_file_usages(file: &SourceFile) -> FileUsages {
    let declared_ranges: HashSet<TextRange> =
        file.symbols.iter().map(|s| s.selection_range).collect();
    let mut usages = FileUsages::default();
    let root = file.parse.syntax();
    visit_node_for_usages(root, &declared_ranges, &mut usages, 0);
    collect_xml_doc_usages(root, &mut usages);
    usages
}

fn visit_node_for_usages(
    node: &SyntaxNode,
    declared_ranges: &HashSet<TextRange>,
    usages: &mut FileUsages,
    interp_depth: usize,
) {
    match node.kind() {
        // Plain namespace `using Foo.Bar;` is never a reference,
        // BUT alias (`using X = List<Order>;`) and static (`using static Helper<Order>;`)
        // can reference types/namespaces in their target expression!
        SyntaxKind::UsingDirective => {
            visit_using_directive_target_usages(node, declared_ranges, usages, interp_depth);
            return;
        }

        // Skip namespace name header, but visit body members.
        SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration => {
            let mut past_header = false;
            for child in node.children() {
                match child {
                    SyntaxElement::Token(tok)
                        if matches!(tok.kind, SyntaxKind::Semicolon | SyntaxKind::OpenBrace) =>
                    {
                        past_header = true;
                    }
                    SyntaxElement::Node(n) if past_header => {
                        visit_node_for_usages(n, declared_ranges, usages, interp_depth);
                    }
                    _ => {}
                }
            }
            return;
        }

        // `[assembly: ...]`, `[return: ...]`, `[Obsolete]` -> skip target specifier token before `:`.
        SyntaxKind::AttributeList => {
            let children = node.children();
            let mut idx = 0;
            if matches!(
                children.get(idx),
                Some(SyntaxElement::Token(t)) if t.kind == SyntaxKind::OpenBracket
            ) {
                idx += 1;
            }
            if matches!(children.get(idx), Some(SyntaxElement::Token(_)))
                && matches!(
                    children.get(idx + 1),
                    Some(SyntaxElement::Token(t)) if t.kind == SyntaxKind::Colon
                )
            {
                idx += 2;
            }
            for child in &children[idx..] {
                visit_element_for_usages(child, declared_ranges, usages, interp_depth);
            }
            return;
        }

        // `[Obsolete(...)]` -> record both `Obsolete` and `ObsoleteAttribute`.
        SyntaxKind::Attribute => {
            let mut saw_name = false;
            for child in node.children() {
                if !saw_name {
                    saw_name = true;
                    record_attribute_name(child, usages);
                    // Also record any generic type arguments inside attribute name, e.g. `[MyAttr<Foo>]`.
                    if let SyntaxElement::Node(n) = child {
                        visit_generic_args_in_name(n, declared_ranges, usages, interp_depth);
                    }
                } else if let SyntaxElement::Node(n) = child {
                    visit_node_for_usages(n, declared_ranges, usages, interp_depth);
                }
            }
            return;
        }

        // `lhs.Member` or `lhs?.Member<T>` or `lhs->Member`
        SyntaxKind::MemberAccessExpression => {
            let children = node.children();
            let mut saw_dot = false;
            for child in children {
                match child {
                    SyntaxElement::Token(tok)
                        if tok.kind == SyntaxKind::Dot || tok.text == "?." || tok.text == "->" =>
                    {
                        saw_dot = true;
                    }
                    elem if !saw_dot => {
                        if let Some(first_ident) = leftmost_ident_text(elem) {
                            usages
                                .qualified_prefixes
                                .insert(strip_verbatim_prefix(first_ident).to_string());
                        }
                        visit_element_for_usages(elem, declared_ranges, usages, interp_depth);
                    }
                    elem => {
                        // Right-hand side of member access: record member name for extension methods
                        // and visit any type arguments (e.g., `.Select<User, string>`),
                        // but do NOT treat the member name itself as a standalone type identifier.
                        record_member_rhs(elem, declared_ranges, usages, interp_depth);
                    }
                }
            }
            return;
        }

        // `Left.Right` or `global::System.Foo`
        SyntaxKind::QualifiedName => {
            let children = node.children();
            let mut saw_sep = false;
            for child in children {
                match child {
                    SyntaxElement::Token(tok)
                        if tok.kind == SyntaxKind::Dot || tok.text == "::" =>
                    {
                        saw_sep = true;
                    }
                    elem if !saw_sep => {
                        if let Some(first_ident) = leftmost_ident_text(elem)
                            && first_ident != "global"
                        {
                            usages
                                .qualified_prefixes
                                .insert(strip_verbatim_prefix(first_ident).to_string());
                        }
                        visit_element_for_usages(elem, declared_ranges, usages, interp_depth);
                    }
                    elem => {
                        // Right side of a qualified name: only visit type arguments (if GenericName).
                        if let SyntaxElement::Node(n) = elem {
                            visit_generic_args_in_name(n, declared_ranges, usages, interp_depth);
                        }
                    }
                }
            }
            return;
        }

        // Named argument `name: expr` -> skip `name` label.
        SyntaxKind::Argument => {
            let children = node.children();
            let start_idx = if children.len() >= 2
                && matches!(&children[0], SyntaxElement::Token(t) if is_ident_like_token(t))
                && matches!(&children[1], SyntaxElement::Token(t) if t.kind == SyntaxKind::Colon)
            {
                2
            } else {
                0
            };
            for child in &children[start_idx..] {
                visit_element_for_usages(child, declared_ranges, usages, interp_depth);
            }
            return;
        }

        // Object initializer `{ Prop = value }` -> skip simple LHS property identifier.
        SyntaxKind::InitializerExpression => {
            for child in node.children() {
                if let SyntaxElement::Node(assign) = child
                    && assign.kind() == SyntaxKind::AssignmentExpression
                    && assign.children().len() >= 3
                    && matches!(&assign.children()[0], SyntaxElement::Token(t) if is_ident_like_token(t))
                    && matches!(&assign.children()[1], SyntaxElement::Token(t) if t.text == "=")
                {
                    for rhs in &assign.children()[2..] {
                        visit_element_for_usages(rhs, declared_ranges, usages, interp_depth);
                    }
                    continue;
                }
                visit_element_for_usages(child, declared_ranges, usages, interp_depth);
            }
            return;
        }

        // `await expr` lowers to `expr.GetAwaiter()`, which may be an extension method!
        SyntaxKind::AwaitExpression => {
            usages.member_access_names.insert("GetAwaiter".to_string());
        }

        // LINQ query expression (`from x in items where ... select ...`) uses System.Linq extension methods.
        SyntaxKind::QueryExpression => {
            for linq_method in [
                "Where",
                "Select",
                "SelectMany",
                "OrderBy",
                "OrderByDescending",
                "ThenBy",
                "ThenByDescending",
                "GroupBy",
                "Join",
                "GroupJoin",
                "Cast",
            ] {
                usages.member_access_names.insert(linq_method.to_string());
            }
        }

        _ => {}
    }

    for child in node.children() {
        visit_element_for_usages(child, declared_ranges, usages, interp_depth);
    }
}

fn visit_using_directive_target_usages(
    node: &SyntaxNode,
    declared_ranges: &HashSet<TextRange>,
    usages: &mut FileUsages,
    interp_depth: usize,
) {
    let children = node.children();
    // 1. Alias directive: `using Alias = TargetType;` -> visit `TargetType` after `=`.
    if let Some(eq_idx) = children
        .iter()
        .position(|c| matches!(c, SyntaxElement::Token(t) if t.text == "="))
    {
        for child in &children[eq_idx + 1..] {
            if matches!(child, SyntaxElement::Token(t) if t.kind == SyntaxKind::Semicolon) {
                break;
            }
            visit_element_for_usages(child, declared_ranges, usages, interp_depth);
        }
        return;
    }

    // 2. Static directive: `using static TargetType;` -> visit `TargetType` after `static`.
    if let Some(static_idx) = children
        .iter()
        .position(|c| matches!(c, SyntaxElement::Token(t) if t.is_keyword("static")))
    {
        for child in &children[static_idx + 1..] {
            if matches!(child, SyntaxElement::Token(t) if t.kind == SyntaxKind::Semicolon) {
                break;
            }
            visit_element_for_usages(child, declared_ranges, usages, interp_depth);
        }
    }
}

fn visit_element_for_usages(
    elem: &SyntaxElement,
    declared_ranges: &HashSet<TextRange>,
    usages: &mut FileUsages,
    interp_depth: usize,
) {
    match elem {
        SyntaxElement::Node(child_node) => {
            visit_node_for_usages(child_node, declared_ranges, usages, interp_depth);
        }
        SyntaxElement::Token(tok) => {
            if tok.kind == SyntaxKind::Identifier && !declared_ranges.contains(&tok.range) {
                let clean = strip_verbatim_prefix(&tok.text);
                if !clean.is_empty() {
                    usages.standalone_identifiers.insert(clean.to_string());
                }
            } else if tok.kind == SyntaxKind::StringLiteral
                && interp_depth < MAX_INTERPOLATION_PARSE_DEPTH
                && is_interpolated_string_literal(&tok.text)
            {
                visit_interpolated_string_usages(&tok.text, usages, interp_depth + 1);
            }
        }
    }
}

fn record_attribute_name(elem: &SyntaxElement, usages: &mut FileUsages) {
    match elem {
        SyntaxElement::Token(tok) if is_ident_like_token(tok) => {
            insert_attr_variants(strip_verbatim_prefix(&tok.text), usages);
        }
        SyntaxElement::Node(node) => match node.kind() {
            SyntaxKind::GenericName => {
                if let Some(tok) = node.child_tokens().find(|t| is_ident_like_token(t)) {
                    insert_attr_variants(strip_verbatim_prefix(&tok.text), usages);
                }
            }
            SyntaxKind::QualifiedName => {
                // E.g. `[System.Obsolete]` -> record leftmost prefix `System` for sub-namespace checks.
                if let Some(first) = leftmost_ident_text(elem)
                    && first != "global"
                {
                    let clean = strip_verbatim_prefix(first);
                    usages.qualified_prefixes.insert(clean.to_string());
                    usages.standalone_identifiers.insert(clean.to_string());
                }
            }
            _ => {}
        },
        _ => {}
    }
}

fn insert_attr_variants(name: &str, usages: &mut FileUsages) {
    usages.standalone_identifiers.insert(name.to_string());
    usages.attribute_names.insert(name.to_string());
    if !name.ends_with("Attribute") {
        let with_suffix = format!("{name}Attribute");
        usages.standalone_identifiers.insert(with_suffix.clone());
        usages.attribute_names.insert(with_suffix);
    }
}

fn record_member_rhs(
    elem: &SyntaxElement,
    declared_ranges: &HashSet<TextRange>,
    usages: &mut FileUsages,
    interp_depth: usize,
) {
    match elem {
        SyntaxElement::Token(tok) if is_ident_like_token(tok) => {
            usages
                .member_access_names
                .insert(strip_verbatim_prefix(&tok.text).to_string());
        }
        SyntaxElement::Node(node) => {
            if node.kind() == SyntaxKind::GenericName {
                if let Some(tok) = node.child_tokens().find(|t| is_ident_like_token(t)) {
                    usages
                        .member_access_names
                        .insert(strip_verbatim_prefix(&tok.text).to_string());
                }
                if let Some(type_args) = node.first_child_by_kind(SyntaxKind::TypeArgumentList) {
                    visit_node_for_usages(type_args, declared_ranges, usages, interp_depth);
                }
            } else {
                visit_node_for_usages(node, declared_ranges, usages, interp_depth);
            }
        }
        _ => {}
    }
}

fn visit_generic_args_in_name(
    node: &SyntaxNode,
    declared_ranges: &HashSet<TextRange>,
    usages: &mut FileUsages,
    interp_depth: usize,
) {
    for desc in node.descendants() {
        if desc.kind() == SyntaxKind::TypeArgumentList {
            visit_node_for_usages(desc, declared_ranges, usages, interp_depth);
        }
    }
}

fn leftmost_ident_text(elem: &SyntaxElement) -> Option<&str> {
    match elem {
        SyntaxElement::Token(tok) if is_ident_like_token(tok) => Some(tok.text.as_str()),
        SyntaxElement::Node(node) => match node.kind() {
            SyntaxKind::QualifiedName | SyntaxKind::MemberAccessExpression => {
                node.children().first().and_then(leftmost_ident_text)
            }
            SyntaxKind::GenericName => node
                .child_tokens()
                .find(|t| is_ident_like_token(t))
                .map(|t| t.text.as_str()),
            _ => None,
        },
        _ => None,
    }
}

// =============================================================================
// XML doc comment `cref="..."` usage extraction
// =============================================================================

fn collect_xml_doc_usages(root: &SyntaxNode, usages: &mut FileUsages) {
    for tok in root.tokens() {
        let mut xml_block = String::new();
        for trivia in tok.leading_trivia.iter().chain(tok.trailing_trivia.iter()) {
            match trivia.kind {
                SyntaxKind::XmlDocComment => {
                    let body = trivia.text.trim_start().strip_prefix("///").unwrap_or(&trivia.text);
                    xml_block.push_str(body);
                    xml_block.push(' ');
                }
                SyntaxKind::MultiLineComment
                    if trivia.text.starts_with("/**") && !trivia.text.starts_with("/***") =>
                {
                    if !xml_block.is_empty() {
                        extract_xml_doc_cref_usages(&xml_block, usages);
                        xml_block.clear();
                    }
                    extract_xml_doc_cref_usages(&trivia.text, usages);
                }
                _ => {
                    if !xml_block.is_empty()
                        && !matches!(trivia.kind, SyntaxKind::Whitespace | SyntaxKind::EndOfLine)
                    {
                        extract_xml_doc_cref_usages(&xml_block, usages);
                        xml_block.clear();
                    }
                }
            }
        }
        if !xml_block.is_empty() {
            extract_xml_doc_cref_usages(&xml_block, usages);
        }
    }
}

fn extract_xml_doc_cref_usages(doc: &str, usages: &mut FileUsages) {
    let bytes = doc.as_bytes();
    let mut i = 0;

    while i + 4 < bytes.len() {
        if &bytes[i..i + 4] == b"cref"
            && (i == 0 || !is_ascii_ident_byte(bytes[i - 1]))
        {
            let mut j = i + 4;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'=' {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                    let quote = bytes[j];
                    let val_start = j + 1;
                    if let Some(rel_end) = bytes[val_start..].iter().position(|&b| b == quote) {
                        let raw_val = &doc[val_start..val_start + rel_end];
                        record_cref_value(raw_val, usages);
                        i = val_start + rel_end + 1;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
}

fn record_cref_value(raw_val: &str, usages: &mut FileUsages) {
    let decoded = raw_val
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    let trimmed = decoded.trim();
    // Strip optional XML doc-id prefix (`T:`, `M:`, `P:`, `F:`, `E:`, `N:`, `!:`).
    let expr = if trimmed.len() >= 2
        && trimmed.as_bytes()[1] == b':'
        && matches!(
            trimmed.as_bytes()[0],
            b'T' | b'M' | b'P' | b'F' | b'E' | b'N' | b'!'
        ) {
        &trimmed[2..]
    } else {
        trimmed
    };

    // Split into dotted/aliased name paths separated by delimiters:
    // `, ( ) { } < > [ ] ; ? * & = + - / % ! ~ ^ |` and whitespace.
    let mut cur_path = String::new();
    for ch in expr.chars() {
        if ch.is_alphanumeric() || matches!(ch, '_' | '@' | '.' | ':') {
            cur_path.push(ch);
        } else if !cur_path.is_empty() {
            record_cref_path(&cur_path, usages);
            cur_path.clear();
        }
    }
    if !cur_path.is_empty() {
        record_cref_path(&cur_path, usages);
    }
}

fn record_cref_path(path: &str, usages: &mut FileUsages) {
    let path = path.trim_matches(['.', ':']);
    if path.is_empty() {
        return;
    }

    // `global::System.Text.StringBuilder` does not rely on any `using` directive.
    if path.starts_with("global::") {
        return;
    }

    // Handle alias qualifier `myAlias::Foo.Bar` -> record `myAlias` as standalone.
    if let Some((alias, _rest)) = path.split_once("::") {
        let clean = strip_verbatim_prefix(alias);
        if is_valid_cref_ident(clean) {
            usages.standalone_identifiers.insert(clean.to_string());
        }
        return;
    }

    let mut segments = path.split('.').filter(|s| !s.is_empty());
    let Some(first_raw) = segments.next() else {
        return;
    };
    let first = strip_verbatim_prefix(first_raw);
    if !is_valid_cref_ident(first) {
        return;
    }

    // Ignore parameter modifier keywords in `cref="Foo.Bar(ref Order, out Money)"`.
    if matches!(
        first,
        "ref" | "out" | "in" | "params" | "this" | "scoped" | "operator" | "implicit" | "explicit"
    ) {
        return;
    }

    usages.standalone_identifiers.insert(first.to_string());

    let mut has_tail = false;
    for seg_raw in segments {
        has_tail = true;
        let seg = strip_verbatim_prefix(seg_raw);
        if is_valid_cref_ident(seg) {
            usages.member_access_names.insert(seg.to_string());
        }
    }
    if has_tail {
        usages.qualified_prefixes.insert(first.to_string());
    }
}

fn is_ascii_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_valid_cref_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_alphabetic() || first == '_')
        && chars.all(|c| c.is_alphanumeric() || c == '_')
}

// =============================================================================
// Interpolated string literal expression hole extraction
// =============================================================================

fn is_interpolated_string_literal(raw: &str) -> bool {
    raw.starts_with('$') || raw.starts_with("@$")
}

fn visit_interpolated_string_usages(raw: &str, usages: &mut FileUsages, interp_depth: usize) {
    let holes = extract_interpolated_string_holes(raw);
    if holes.is_empty() {
        return;
    }
    let empty_declared = HashSet::new();
    for hole_expr in holes {
        let trimmed = hole_expr.trim();
        if trimmed.is_empty() {
            continue;
        }
        let wrapped = format!("_ = ({trimmed});");
        let parsed = parse(&wrapped);
        visit_node_for_usages(parsed.syntax(), &empty_declared, usages, interp_depth);
    }
}

fn extract_interpolated_string_holes(raw: &str) -> Vec<String> {
    let bytes = raw.as_bytes();
    let mut idx = 0;
    let mut is_verbatim = false;
    let mut dollar_count = 0usize;

    while idx < bytes.len() {
        match bytes[idx] {
            b'$' => {
                dollar_count += 1;
                idx += 1;
            }
            b'@' => {
                is_verbatim = true;
                idx += 1;
            }
            _ => break,
        }
    }
    if dollar_count == 0 || bytes.get(idx) != Some(&b'"') {
        return Vec::new();
    }

    // Count opening quotes to detect raw string literals (`"""..."""`).
    let quote_start = idx;
    while bytes.get(idx) == Some(&b'"') {
        idx += 1;
    }
    let quote_count = idx - quote_start;
    let is_raw = quote_count >= 3;
    if !is_raw {
        // Regular or verbatim interpolated string: single opening quote.
        idx = quote_start + 1;
    }

    let mut end_limit = bytes.len();
    if is_raw {
        // Strip trailing closing quotes.
        let mut back = end_limit;
        while back > idx && matches!(bytes[back - 1], b'u' | b'U' | b'8') {
            back -= 1;
        }
        let close_end = back;
        while back > idx && bytes[back - 1] == b'"' {
            back -= 1;
        }
        if close_end - back >= quote_count {
            end_limit = back;
        }
    } else if end_limit > idx && bytes[end_limit - 1] == b'"' {
        end_limit -= 1;
    }

    let mut holes = Vec::new();
    while idx < end_limit {
        let b = bytes[idx];
        if !is_raw && !is_verbatim && b == b'\\' {
            idx = (idx + 2).min(end_limit);
            continue;
        }
        if !is_raw && is_verbatim && b == b'"' && bytes.get(idx + 1) == Some(&b'"') {
            idx += 2;
            continue;
        }
        if b == b'{' {
            let run_start = idx;
            while idx < end_limit && bytes[idx] == b'{' {
                idx += 1;
            }
            let brace_run = idx - run_start;
            if is_raw {
                if brace_run >= dollar_count && brace_run < dollar_count * 2 {
                    let hole_start = idx;
                    if let Some((hole_end, next_idx)) =
                        scan_interpolation_hole(raw, hole_start, end_limit, dollar_count)
                    {
                        push_hole_parts(&raw[hole_start..hole_end], &mut holes);
                        idx = next_idx;
                        continue;
                    }
                }
            } else if brace_run % 2 == 1 {
                let hole_start = idx;
                if let Some((hole_end, next_idx)) =
                    scan_interpolation_hole(raw, hole_start, end_limit, 1)
                {
                    push_hole_parts(&raw[hole_start..hole_end], &mut holes);
                    idx = next_idx;
                    continue;
                }
            }
            continue;
        }
        idx += 1;
    }

    holes
}

fn scan_interpolation_hole(
    raw: &str,
    start: usize,
    limit: usize,
    close_braces_needed: usize,
) -> Option<(usize, usize)> {
    let bytes = raw.as_bytes();
    let mut i = start;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut brace_depth = 0usize;
    let mut expr_end: Option<usize> = None;

    while i < limit {
        let b = bytes[i];
        match b {
            b'"' => {
                // Skip nested string literal inside interpolation expression.
                let verbatim = i > start && bytes[i - 1] == b'@';
                i += 1;
                while i < limit {
                    if verbatim {
                        if bytes[i] == b'"' {
                            if bytes.get(i + 1) == Some(&b'"') {
                                i += 2;
                                continue;
                            }
                            i += 1;
                            break;
                        }
                    } else if bytes[i] == b'\\' {
                        i = (i + 2).min(limit);
                        continue;
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
            b'\'' => {
                i += 1;
                while i < limit {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(limit);
                        continue;
                    }
                    if bytes[i] == b'\'' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
            b'(' => paren_depth += 1,
            b')' => paren_depth = paren_depth.saturating_sub(1),
            b'[' => bracket_depth += 1,
            b']' => bracket_depth = bracket_depth.saturating_sub(1),
            b'{' => brace_depth += 1,
            b':' if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 && expr_end.is_none() => {
                // Format specifier starts at depth-0 `:` (unless `::`).
                if bytes.get(i + 1) == Some(&b':') {
                    i += 2;
                    continue;
                }
                expr_end = Some(i);
            }
            b'}' => {
                if brace_depth > 0 {
                    brace_depth -= 1;
                } else if paren_depth == 0 && bracket_depth == 0 {
                    let close_start = i;
                    let mut count = 0;
                    while i < limit && bytes[i] == b'}' && count < close_braces_needed {
                        i += 1;
                        count += 1;
                    }
                    if count == close_braces_needed {
                        return Some((expr_end.unwrap_or(close_start), i));
                    }
                    continue;
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn push_hole_parts(hole: &str, out: &mut Vec<String>) {
    // Split off optional alignment clause `,expr` at depth 0 so both main expr and alignment expr parse cleanly.
    let bytes = hole.as_bytes();
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    let mut in_str = false;
    let mut split_at = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b'{' => brace += 1,
            b'}' => brace = brace.saturating_sub(1),
            b',' if paren == 0 && bracket == 0 && brace == 0 => {
                split_at = Some(i);
                break;
            }
            _ => {}
        }
        i += 1;
    }

    if let Some(pos) = split_at {
        out.push(hole[..pos].to_string());
        out.push(hole[pos + 1..].to_string());
    } else {
        out.push(hole.to_string());
    }
}
