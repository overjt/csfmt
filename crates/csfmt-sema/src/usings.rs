use std::collections::HashSet;

use csfmt_syntax::{SyntaxElement, SyntaxKind, SyntaxNode, SyntaxToken, SyntaxTrivia, TextRange, parse};

use crate::index::{
    EXTENSION_OPERATOR, SourceFile, SymbolKind, UsingDirectiveInfo, UsingKind, WorkspaceIndex, is_ident_like_token,
    member_name, simplify_type_name, strip_verbatim_prefix,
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
    /// Contextual keywords, which can also be the names of types and aliases.
    contextual_keywords: HashSet<String>,
    /// Attribute names (both raw `Foo` and `FooAttribute`).
    attribute_names: HashSet<String>,
    /// Member names appearing on the RHS of `.`, `?.`, or `->` (for extension method detection).
    member_access_names: HashSet<String>,
    /// Names used where only a type can be: base lists, `new`, type arguments, attributes, the type
    /// of a declaration.
    type_names: HashSet<String>,
    /// Extension methods the compiler calls for a construct that does not name them (`foreach`,
    /// `await`, deconstruction, collection initializers, `fixed`).
    implicit_calls: HashSet<&'static str>,
    /// Leftmost identifiers of qualified names or member accesses (for sub-namespace qualification detection).
    qualified_prefixes: HashSet<String>,
}

impl FileUsages {
    fn extend(&mut self, other: FileUsages) {
        self.standalone_identifiers
            .extend(other.standalone_identifiers);
        self.attribute_names.extend(other.attribute_names);
        self.member_access_names.extend(other.member_access_names);
        self.contextual_keywords.extend(other.contextual_keywords);
        self.type_names.extend(other.type_names);
        self.implicit_calls.extend(other.implicit_calls);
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

        // A name nothing in the index explains comes from a reference or a generated source that csfmt
        // does not have: any `using` of the file could be the one that brings it.
        let resolved = !self.unresolved_files.contains(uri) && self.explains_names(file, &file_usages);
        let globals_resolved = resolved
            && !self.hidden_global_usages.contains(uri)
            && workspace_usages.is_some()
            && self
                .files
                .values()
                .all(|f| !self.unresolved_files.contains(&f.uri) && self.explains_names(f, &collect_file_usages(f)));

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
                    confident: !shares_line(file, directive),
                });
                continue;
            }

            let usages = if directive.is_global {
                workspace_usages.as_ref().unwrap_or(&file_usages)
            } else {
                &file_usages
            };

            let (is_used, known) = self.evaluate_using_directive(directive, usages);
            if !is_used {
                let is_alias = matches!(directive.kind, UsingKind::Alias { .. });
                let confident = known
                    && !shares_line(file, directive)
                    && if directive.is_global { globals_resolved } else { resolved || is_alias };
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

    /// Removes the unused `using` directives of `uri` that [`Self::unused_usings`] is confident of.
    ///
    /// Returns the new source and how many it removed; `None` if `uri` is not indexed. Comments and
    /// blank lines are handled like Roslyn's `CSharpRemoveUnnecessaryImportsService.Rewriter` does.
    pub fn remove_unused_usings(&self, uri: &str) -> Option<(String, usize)> {
        let file = self.files.get(uri)?;
        let unused: HashSet<TextRange> =
            self.unused_usings(uri).into_iter().filter(|u| u.confident).map(|u| u.range).collect();
        if unused.is_empty() {
            return Some((file.source.clone(), 0));
        }
        let mut edits = Vec::new();
        rewrite_usings(file.parse.syntax(), &file.source, &unused, &mut edits);
        edits.sort_by_key(|(range, _): &(TextRange, String)| range.start);
        let mut out = String::with_capacity(file.source.len());
        let mut end = 0;
        for (range, text) in &edits {
            out.push_str(&file.source[end..range.start]);
            out.push_str(text);
            end = range.end;
        }
        out.push_str(&file.source[end..]);
        Some((out, unused.len()))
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
                    || usages.contextual_keywords.contains(normalized)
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
                        if ((member.is_static || member.kind.is_type() || member.kind == SymbolKind::EnumMember)
                            && is_identifier_used(&member.name, usages))
                            || (member.is_extension && is_extension_used(&member.name, usages))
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
                    // An extension method is only imported as one.
                    if m.is_static
                        && (is_identifier_used(member_name(&m.name), usages)
                            || (m.is_extension && is_extension_used(&m.name, usages)))
                    {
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
            if is_extension_used(&ext.method_name, usages) {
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

    /// Whether the index explains every name `file` uses: a type has to be in a namespace the file
    /// can see (or nested in another type), and any other name declared somewhere. `usages` are the
    /// file's own.
    fn explains_names(&self, file: &SourceFile, usages: &FileUsages) -> bool {
        let mut visible: HashSet<&str> = HashSet::from([""]);
        visible.extend(self.project_usings.iter().map(String::as_str));
        let mut aliases: HashSet<&str> = HashSet::new();
        for directive in file.usings.iter().chain(self.global_usings()) {
            match &directive.kind {
                UsingKind::Namespace => {
                    visible.insert(&directive.target);
                }
                UsingKind::Alias { alias } => {
                    aliases.insert(strip_verbatim_prefix(alias));
                }
                UsingKind::Static => {}
            }
        }
        for namespace in &file.namespaces {
            let mut namespace = namespace.as_str();
            visible.insert(namespace);
            while let Some((parent, _)) = namespace.rsplit_once('.') {
                visible.insert(parent);
                namespace = parent;
            }
        }
        // A `using` inside a namespace can name a namespace relative to it.
        let relative: Vec<String> = file
            .usings
            .iter()
            .filter(|u| !u.enclosing_namespace.is_empty())
            .flat_map(|u| {
                let mut parents = vec![u.enclosing_namespace.as_str()];
                while let Some((parent, _)) = parents[parents.len() - 1].rsplit_once('.') {
                    parents.push(parent);
                }
                parents.into_iter().map(|p| format!("{p}.{}", u.target)).collect::<Vec<_>>()
            })
            .collect();
        visible.extend(relative.iter().map(String::as_str));

        let mut types: HashSet<&str> = aliases;
        for namespace in visible {
            types.extend(self.types_in_namespace(namespace).iter().map(|t| strip_verbatim_prefix(&t.name)));
        }
        let explains_type = |name: &str| {
            types.contains(name)
                || self.dll_nested_types.contains(name)
                || self.source_nested_types.contains(name)
                || file.type_parameters.contains(name)
        };
        let explains_name =
            |name: &str| self.source_names.contains(name) || self.dll_names.contains(name) || explains_type(name);
        usages.type_names.iter().all(|n| explains_type(n))
            && usages.attributes().all(|n| explains_type(n) || explains_type(&format!("{n}Attribute")))
            && usages.standalone_identifiers.iter().all(|n| {
                // No type or generated member is expected to start in lower case: it is a local
                // declared in a form `declared_names` does not see.
                !n.starts_with(char::is_uppercase) || usages.attribute_names.contains(n) || explains_name(n)
            })
            && usages.member_access_names.iter().all(|n| explains_name(n))
    }
}

impl FileUsages {
    /// The attributes as written.
    fn attributes(&self) -> impl Iterator<Item = &String> {
        self.attribute_names.iter().filter(|n| {
            // `insert_attr_variants` adds both spellings.
            !n.strip_suffix("Attribute").is_some_and(|short| self.attribute_names.contains(short))
        })
    }
}

// =============================================================================
// Removal (Roslyn's `CSharpRemoveUnnecessaryImportsService.Rewriter`)
// =============================================================================

/// Another `using` directive is on a line of `directive`. Roslyn formats what is left of such a
/// line; csfmt leaves it alone.
fn shares_line(file: &SourceFile, directive: &UsingDirectiveInfo) -> bool {
    let line = |offset: usize| file.line_index.line_col(offset).line;
    file.usings.iter().any(|other| {
        other.range != directive.range
            && line(other.range.start) <= line(directive.range.end)
            && line(directive.range.start) <= line(other.range.end)
    })
}

fn is_end_of_line(trivia: &SyntaxTrivia) -> bool {
    trivia.kind == SyntaxKind::EndOfLine
}

/// `ShouldPreserveTrivia`: there is more than white space.
fn should_preserve(trivia: &[SyntaxTrivia]) -> bool {
    trivia.iter().any(|t| !matches!(t.kind, SyntaxKind::Whitespace | SyntaxKind::EndOfLine) && t.text != "\u{feff}")
}

/// `WithoutLeadingBlankLines`: drops the lines that are only white space at the start.
fn without_leading_blank_lines(trivia: &mut Vec<SyntaxTrivia>) {
    while let Some(eol) = trivia.iter().position(|t| t.kind != SyntaxKind::Whitespace)
        && is_end_of_line(&trivia[eol])
    {
        trivia.drain(..=eol);
    }
}

/// Puts `moved`, the leading trivia of a removed directive, before `trivia`. It ends with the
/// directive's indentation: Roslyn then formats the directives, which leaves it only once, and not
/// on a blank line.
fn prepend(mut moved: Vec<SyntaxTrivia>, trivia: &mut Vec<SyntaxTrivia>) {
    if moved.last().is_some_and(|t| t.kind == SyntaxKind::Whitespace)
        && trivia.first().is_some_and(|t| matches!(t.kind, SyntaxKind::Whitespace | SyntaxKind::EndOfLine))
    {
        moved.pop();
    }
    trivia.splice(0..0, moved);
}

/// `RemoveUnnecessaryImportsHelpers.StripNewLines`.
fn strip_new_lines(trivia: &mut Vec<SyntaxTrivia>) {
    let first = trivia.iter().position(|t| !is_end_of_line(t)).unwrap_or(trivia.len());
    trivia.drain(..first);
    while trivia.len() >= 3 && trivia[trivia.len() - 3..].iter().all(is_end_of_line) {
        trivia.pop();
    }
}

/// Adds the edits that remove the `unused` directives of the compilation unit or namespace `node`
/// and of the namespaces inside it.
fn rewrite_usings(node: &SyntaxNode, source: &str, unused: &HashSet<TextRange>, edits: &mut Vec<(TextRange, String)>) {
    for child in node.child_nodes() {
        if matches!(child.kind(), SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration) {
            rewrite_usings(child, source, unused, edits);
        }
    }
    let usings: Vec<&SyntaxNode> = node.children_by_kind(SyntaxKind::UsingDirective).collect();
    let removed: Vec<bool> = usings.iter().map(|u| unused.contains(&u.trimmed_range())).collect();
    let Some(last) = usings.last().filter(|_| removed.contains(&true)).and_then(|u| u.last_token()) else {
        return;
    };
    // The token after the directives.
    let index = node.children().iter().rposition(|c| c.as_node().is_some_and(|n| n.kind() == SyntaxKind::UsingDirective));
    let next = index.and_then(|i| node.children()[i + 1..].iter().find_map(|c| match c {
        SyntaxElement::Token(token) => Some(token),
        SyntaxElement::Node(node) => node.first_token(),
    }));

    let mut leading: Vec<Vec<SyntaxTrivia>> =
        usings.iter().map(|u| u.first_token().map(|t| t.leading_trivia.clone()).unwrap_or_default()).collect();
    let start = leading[0].first().map_or(usings[0].trimmed_range().start, |t| t.range.start);
    let has_bom = leading[0].first().is_some_and(|t| t.text == "\u{feff}");
    if has_bom {
        leading[0].remove(0);
    }

    // `ProcessUsings`.
    let mut final_trivia = Vec::new();
    let mut first_kept = true;
    let mut passed_trivia = false;
    for i in 0..usings.len() {
        if removed[i] {
            let trivia = std::mem::take(&mut leading[i]);
            let is_first_in_file_scoped = i == 0 && node.kind() == SyntaxKind::FileScopedNamespaceDeclaration;
            if should_preserve(&trivia) || is_first_in_file_scoped {
                if i + 1 < usings.len() {
                    if should_preserve(&leading[i + 1]) {
                        prepend(trivia, &mut leading[i + 1]);
                    } else {
                        leading[i + 1] = trivia;
                    }
                    passed_trivia = true;
                } else {
                    final_trivia = trivia;
                }
            }
        } else if first_kept {
            if i > 0 && !passed_trivia {
                without_leading_blank_lines(&mut leading[i]);
            }
            first_kept = false;
        }
    }

    let mut out = String::from(if has_bom { "\u{feff}" } else { "" });
    let push = |out: &mut String, trivia: &[SyntaxTrivia]| trivia.iter().for_each(|t| out.push_str(&t.text));
    for ((directive, leading), _) in usings.iter().zip(&leading).zip(&removed).filter(|(_, removed)| !**removed) {
        push(&mut out, leading);
        let range = directive.trimmed_range();
        out.push_str(&source[range.start..range.end]);
        if let Some(token) = directive.last_token() {
            push(&mut out, &token.trailing_trivia);
        }
    }
    let mut end = last.trailing_trivia.last().map_or(last.range.end, |t| t.range.end);
    if let Some(next) = next {
        let mut trivia = next.leading_trivia.clone();
        let all_removed = !removed.contains(&false);
        if all_removed && trivia.first().is_some_and(is_end_of_line) {
            trivia.remove(0);
        }
        prepend(final_trivia, &mut trivia);
        let has_externs = node.first_child_by_kind(SyntaxKind::ExternAliasDirective).is_some();
        if all_removed && !has_externs && !matches!(next.kind, SyntaxKind::Eof | SyntaxKind::CloseBrace) {
            strip_new_lines(&mut trivia);
        }
        push(&mut out, &trivia);
        end = next.range.start;
    }
    edits.push((TextRange::new(start, end), out));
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

fn is_extension_used(name: &str, usages: &FileUsages) -> bool {
    let clean = strip_verbatim_prefix(name);
    clean == EXTENSION_OPERATOR
        || usages.member_access_names.contains(clean)
        || usages.implicit_calls.contains(clean)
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
    collect_implicit_calls(root, &mut usages);
    collect_type_names(root, &mut usages);
    collect_xml_doc_usages(root, &mut usages);
    usages
}

/// Records the extension methods that constructs of the file can call. Which of them a construct
/// needs depends on types, so any that it could call counts.
fn collect_implicit_calls(root: &SyntaxNode, usages: &mut FileUsages) {
    for node in root.descendants() {
        match node.kind() {
            SyntaxKind::ForEachStatement => {
                usages.implicit_calls.extend(["GetEnumerator", "GetAsyncEnumerator"]);
            }
            SyntaxKind::CollectionExpression => {
                usages.implicit_calls.extend(["Add", "GetEnumerator"]);
            }
            SyntaxKind::InitializerExpression => {
                usages.implicit_calls.insert("Add");
            }
            // `(a, b) = x`, `var (a, b) = x`; an arm's pattern can be positional.
            SyntaxKind::TupleExpression | SyntaxKind::SwitchExpression => {
                usages.implicit_calls.insert("Deconstruct");
            }
            _ => {}
        }
    }
    let mut in_pattern = false;
    for token in root.tokens() {
        // `is (1, 2)`, `case Point(1, 2)`: a parenthesis in what can be a pattern.
        in_pattern = match token.text.as_str() {
            "is" | "case" | "and" | "or" | "not" => true,
            "(" if in_pattern => {
                usages.implicit_calls.insert("Deconstruct");
                true
            }
            "{" | ":" | "," | "." | "<" | ">" | "[" | "]" => in_pattern,
            _ => in_pattern && is_ident_like_token(token),
        };
        match token.text.as_str() {
            "await" => usages.implicit_calls.extend(["GetAwaiter", "GetAsyncEnumerator"]),
            "fixed" => usages.implicit_calls.extend(["GetPinnableReference"]),
            "foreach" => usages.implicit_calls.extend(["GetEnumerator", "GetAsyncEnumerator"]),
            _ => {}
        }
    }
}

/// Records the simple names used where only a type (or an alias) can be.
fn collect_type_names(node: &SyntaxNode, usages: &mut FileUsages) {
    if node.kind() == SyntaxKind::UsingDirective {
        return;
    }
    let children = node.children();
    let mut after_new = false;
    for (i, child) in children.iter().enumerate() {
        let next = children.get(i + 1);
        let is_type = match node.kind() {
            SyntaxKind::BaseList | SyntaxKind::TypeArgumentList | SyntaxKind::TypeOfExpression => true,
            SyntaxKind::ObjectCreationExpression => std::mem::take(&mut after_new),
            // `Foo x`: contextual keywords are not identifiers here.
            _ => {
                let previous = i.checked_sub(1).map(|p| &children[p]);
                matches!(next, Some(SyntaxElement::Token(t)) if t.kind == SyntaxKind::Identifier)
                    && !matches!(previous, Some(SyntaxElement::Token(t)) if t.kind == SyntaxKind::Dot || t.text == "::")
            }
        };
        after_new |= matches!(child, SyntaxElement::Token(t) if t.is_keyword("new"));
        if is_type && let Some(token) = simple_name(child) {
            usages.type_names.insert(strip_verbatim_prefix(&token.text).to_string());
        }
        if let SyntaxElement::Node(child) = child {
            collect_type_names(child, usages);
        }
    }
}

/// The identifier of `Foo` or `Foo<T>`.
fn simple_name(element: &SyntaxElement) -> Option<&SyntaxToken> {
    match element {
        SyntaxElement::Token(token) => (token.kind == SyntaxKind::Identifier).then_some(token),
        SyntaxElement::Node(node) if node.kind() == SyntaxKind::GenericName => {
            node.child_tokens().find(|t| t.kind == SyntaxKind::Identifier)
        }
        SyntaxElement::Node(node) if matches!(node.kind(), SyntaxKind::NullableType | SyntaxKind::ArrayType) => {
            node.children().first().and_then(simple_name)
        }
        SyntaxElement::Node(_) => None,
    }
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

        // Object initializer `{ Prop = value }`: `Prop` is a member, maybe an extension property.
        SyntaxKind::InitializerExpression => {
            for child in node.children() {
                if let SyntaxElement::Node(assign) = child
                    && assign.kind() == SyntaxKind::AssignmentExpression
                    && let [SyntaxElement::Token(name), SyntaxElement::Token(eq), values @ ..] = assign.children()
                    && is_ident_like_token(name)
                    && eq.text == "="
                {
                    usages.member_access_names.insert(strip_verbatim_prefix(&name.text).to_string());
                    for value in values {
                        visit_element_for_usages(value, declared_ranges, usages, interp_depth);
                    }
                    continue;
                }
                visit_element_for_usages(child, declared_ranges, usages, interp_depth);
            }
            return;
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
                usages.implicit_calls.insert(linq_method);
            }
        }

        _ => {}
    }

    for (i, child) in node.children().iter().enumerate() {
        // `is { Prop: 1 }`: the member of a property pattern, maybe an extension property.
        if let SyntaxElement::Token(name) = child
            && name.kind == SyntaxKind::Identifier
            && matches!(node.children().get(i + 1), Some(SyntaxElement::Token(t)) if t.kind == SyntaxKind::Colon)
        {
            usages.member_access_names.insert(strip_verbatim_prefix(&name.text).to_string());
        }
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
            } else if tok.kind == SyntaxKind::ContextualKeyword {
                // `var` can be an alias.
                usages.contextual_keywords.insert(tok.text.clone());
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
