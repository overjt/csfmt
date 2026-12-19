use std::collections::HashMap;

use csfmt_metadata::{FieldInfo, MethodInfo, TypeInfo};
use csfmt_syntax::{SyntaxElement, SyntaxKind, SyntaxNode, SyntaxToken, TextRange};

use crate::index::{
    SourceFile, Symbol, SymbolKind, UsingKind, WorkspaceIndex, clean_name_or_type,
    is_ident_like_token, join_qualified, simplify_type_name,
};
use crate::types::{find_scoped_symbol, split_member_access};

/// A concrete location inside a workspace `.cs` source file.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Location {
    pub uri: String,
    pub range: TextRange,
    /// 1-indexed line number.
    pub line: usize,
    /// 1-indexed column number.
    pub column: usize,
}

/// Markdown hover card for a symbol or expression under the cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoverInfo {
    /// Markdown content suitable for LSP `MarkupContent(Markdown)`.
    pub contents: String,
    /// Highlighted token range in the source file.
    pub range: TextRange,
}

/// Summary statistics for the current `WorkspaceIndex`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceStats {
    pub file_count: usize,
    pub assembly_count: usize,
    pub symbol_count: usize,
    pub dll_type_count: usize,
    pub extension_method_count: usize,
}

#[derive(Debug, Clone)]
enum ResolvedTarget {
    WorkspaceSymbol(Symbol),
    VarKeyword {
        variable_name: String,
        inferred_type: String,
        is_apparent: bool,
    },
    DllType {
        assembly_name: String,
        type_info: TypeInfo,
    },
    DllMethod {
        assembly_name: String,
        type_info: TypeInfo,
        method_info: MethodInfo,
    },
    DllField {
        assembly_name: String,
        type_info: TypeInfo,
        field_info: FieldInfo,
    },
}

impl WorkspaceIndex {
    /// Returns all declared symbols in `uri` in source order.
    pub fn document_symbols(&self, uri: &str) -> Vec<Symbol> {
        self.files
            .get(uri)
            .map(|f| f.symbols.clone())
            .unwrap_or_default()
    }

    /// Resolves the definition location of the symbol at `byte_offset` in `uri`.
    ///
    /// Supports local variables, parameters, class members, same-file types, and cross-file
    /// workspace types/members. Also jumps from a `var` keyword to the inferred workspace type.
    pub fn goto_definition(&self, uri: &str, byte_offset: usize) -> Option<Location> {
        let file = self.files.get(uri)?;
        let (target, _) = self.resolve_at_offset(file, byte_offset)?;

        match target {
            ResolvedTarget::WorkspaceSymbol(sym) => self.location_for(&sym.uri, sym.selection_range),
            ResolvedTarget::VarKeyword { inferred_type, .. } => {
                let ty_sym = self
                    .resolve_type_symbols(file, &inferred_type)
                    .into_iter()
                    .next()?;
                self.location_for(&ty_sym.uri, ty_sym.selection_range)
            }
            ResolvedTarget::DllType { .. }
            | ResolvedTarget::DllMethod { .. }
            | ResolvedTarget::DllField { .. } => None,
        }
    }

    /// Finds all references to the symbol at `byte_offset` in `uri` across the entire workspace.
    pub fn find_references(&self, uri: &str, byte_offset: usize) -> Vec<Location> {
        let Some(origin_file) = self.files.get(uri) else {
            return Vec::new();
        };
        let Some((target, _)) = self.resolve_at_offset(origin_file, byte_offset) else {
            return Vec::new();
        };

        let mut results = Vec::new();

        match &target {
            ResolvedTarget::WorkspaceSymbol(sym) => {
                let candidate_names = reference_candidate_names(&sym.name, sym.kind.is_type());
                if sym.kind.is_local() {
                    if let Some(target_file) = self.files.get(&sym.uri) {
                        self.collect_matching_references(
                            target_file,
                            &candidate_names,
                            sym.scope_range,
                            &target,
                            &mut results,
                        );
                    }
                } else {
                    for file in self.files.values() {
                        self.collect_matching_references(
                            file,
                            &candidate_names,
                            None,
                            &target,
                            &mut results,
                        );
                    }
                }
            }
            ResolvedTarget::DllType { type_info, .. } => {
                let candidate_names = reference_candidate_names(&type_info.name, true);
                for file in self.files.values() {
                    self.collect_matching_references(
                        file,
                        &candidate_names,
                        None,
                        &target,
                        &mut results,
                    );
                }
            }
            ResolvedTarget::DllMethod { method_info, .. } => {
                let candidate_names = vec![method_info.name.as_str()];
                for file in self.files.values() {
                    self.collect_matching_references(
                        file,
                        &candidate_names,
                        None,
                        &target,
                        &mut results,
                    );
                }
            }
            ResolvedTarget::DllField { field_info, .. } => {
                let candidate_names = vec![field_info.name.as_str()];
                for file in self.files.values() {
                    self.collect_matching_references(
                        file,
                        &candidate_names,
                        None,
                        &target,
                        &mut results,
                    );
                }
            }
            ResolvedTarget::VarKeyword { .. } => {}
        }

        results.sort_by(|a, b| {
            a.uri
                .cmp(&b.uri)
                .then(a.range.start.cmp(&b.range.start))
                .then(a.range.end.cmp(&b.range.end))
        });
        results.dedup();
        results
    }

    /// Returns Markdown hover information for the symbol, inferred `var`, or `.dll` metadata item
    /// under `byte_offset` in `uri`.
    pub fn hover(&self, uri: &str, byte_offset: usize) -> Option<HoverInfo> {
        let file = self.files.get(uri)?;
        let (target, tok_range) = self.resolve_at_offset(file, byte_offset)?;

        let contents = match target {
            ResolvedTarget::VarKeyword {
                variable_name,
                inferred_type,
                is_apparent,
                ..
            } => {
                let note = if is_apparent {
                    "apparent type"
                } else {
                    "inferred from expression"
                };
                format!(
                    "```csharp\n{inferred_type}\n```\nInferred type ({note}) for `var {variable_name}`"
                )
            }
            ResolvedTarget::WorkspaceSymbol(sym) => self.format_workspace_symbol_hover(&sym),
            ResolvedTarget::DllType {
                assembly_name,
                type_info,
            } => format_dll_type_hover(&assembly_name, &type_info),
            ResolvedTarget::DllMethod {
                assembly_name,
                type_info,
                method_info,
            } => format_dll_method_hover(&assembly_name, &type_info, &method_info),
            ResolvedTarget::DllField {
                assembly_name,
                type_info,
                field_info,
            } => format_dll_field_hover(&assembly_name, &type_info, &field_info),
        };

        Some(HoverInfo {
            contents,
            range: tok_range,
        })
    }

    /// Computes summary statistics for the workspace index.
    pub fn stats(&self) -> WorkspaceStats {
        let file_count = self.files.len();
        let assembly_count = self.assemblies.len();
        let symbol_count = self.files.values().map(|f| f.symbols.len()).sum();
        let dll_type_count = self.assemblies.iter().map(|a| a.types.len()).sum();
        let source_exts: usize = self
            .files
            .values()
            .map(|f| f.extension_methods.len())
            .sum();
        let dll_exts: usize = self
            .assemblies
            .iter()
            .map(|a| a.extension_methods.len())
            .sum();

        WorkspaceStats {
            file_count,
            assembly_count,
            symbol_count,
            dll_type_count,
            extension_method_count: source_exts + dll_exts,
        }
    }

    // -------------------------------------------------------------------------
    // Internal resolution engine
    // -------------------------------------------------------------------------

    fn location_for(&self, uri: &str, range: TextRange) -> Option<Location> {
        let file = self.files.get(uri)?;
        let (line, column) = file.line_index.line_col_one_based(range.start);
        Some(Location {
            uri: uri.to_string(),
            range,
            line,
            column,
        })
    }

    fn collect_matching_references(
        &self,
        file: &SourceFile,
        candidate_names: &[&str],
        scope_filter: Option<TextRange>,
        target: &ResolvedTarget,
        out: &mut Vec<Location>,
    ) {
        for tok in file.parse.syntax().tokens() {
            if !is_ident_like_token(tok) {
                continue;
            }
            if !candidate_names.contains(&tok.text.as_str()) {
                continue;
            }
            if let Some(scope) = scope_filter
                && !(scope.start <= tok.range.start && tok.range.end <= scope.end)
            {
                continue;
            }
            if let Some((resolved, _)) = self.resolve_at_offset(file, tok.range.start)
                && targets_match(&resolved, target)
            {
                let (line, column) = file.line_index.line_col_one_based(tok.range.start);
                out.push(Location {
                    uri: file.uri.clone(),
                    range: tok.range,
                    line,
                    column,
                });
            }
        }
    }

    fn resolve_at_offset(
        &self,
        file: &SourceFile,
        byte_offset: usize,
    ) -> Option<(ResolvedTarget, TextRange)> {
        let (tok, ancestors) = find_token_with_ancestors(file.parse.syntax(), byte_offset)?;

        // 0. `var` keyword -> inferred type hint.
        if tok.is_keyword("var") {
            let hints = self.var_type_hints(&file.uri);
            if let Some(hint) = hints.into_iter().find(|h| h.range == tok.range) {
                return Some((
                    ResolvedTarget::VarKeyword {
                        variable_name: hint.variable_name,
                        inferred_type: hint.inferred_type,
                        is_apparent: hint.is_apparent,
                    },
                    tok.range,
                ));
            }
            return None;
        }

        if !is_ident_like_token(tok) {
            return None;
        }

        // Ignore plain namespace segments in `using Foo.Bar;` (but allow alias target / static target types).
        if ancestors
            .iter()
            .any(|n| n.kind() == SyntaxKind::UsingDirective)
        {
            return self.resolve_in_using_directive(file, tok, &ancestors);
        }

        // Ignore namespace header names in `namespace Foo.Bar;`.
        if is_in_namespace_header(tok, &ancestors) {
            return None;
        }

        // 1. Direct declaration site in this file.
        if let Some(sym) = file
            .symbols
            .iter()
            .find(|s| s.selection_range == tok.range)
        {
            return Some((ResolvedTarget::WorkspaceSymbol(sym.clone()), tok.range));
        }

        let enclosing_type = find_enclosing_type_qname(&ancestors);
        let in_attribute = ancestors.iter().any(|n| n.kind() == SyntaxKind::Attribute);

        // 2. Right-hand side of a `MemberAccessExpression` (`receiver.Member`).
        if let Some(ma) = find_member_access_for_rhs(tok, &ancestors) {
            if let Some(target) =
                self.resolve_member_access_rhs(file, ma, tok, enclosing_type.as_deref())
            {
                return Some((target, tok.range));
            }
            return None;
        }

        // 3. Qualified name (`Namespace.Type` or `Outer.Inner`): check full qualified name first.
        if let Some(qn) = ancestors
            .iter()
            .rev()
            .find(|n| n.kind() == SyntaxKind::QualifiedName)
        {
            let qname_text = clean_name_or_type(&SyntaxElement::Node((*qn).clone()));
            let (qfull, _) = simplify_type_name(&qname_text);
            if qfull.ends_with(&tok.text) {
                if let Some(sym) = self
                    .all_symbols()
                    .find(|s| s.kind.is_type() && s.qualified_name == qfull)
                {
                    return Some((ResolvedTarget::WorkspaceSymbol(sym.clone()), tok.range));
                }
                if let Some((asm_name, ty)) = self.find_dll_type_by_full_name(&qfull) {
                    return Some((
                        ResolvedTarget::DllType {
                            assembly_name: asm_name,
                            type_info: ty,
                        },
                        tok.range,
                    ));
                }
            }
        }

        // 4. Standalone identifier: locals -> params -> enclosing type members -> types -> using static -> DLLs.
        let name = tok.text.as_str();

        // 4a. Local variable / parameter / local function in lexical scope.
        if let Some(sym) = find_scoped_symbol(file, name, tok.range.start) {
            return Some((ResolvedTarget::WorkspaceSymbol(sym.clone()), tok.range));
        }

        // 4b. Member of the enclosing type (field, property, method, event, enum member, nested type).
        if let Some(ref enc_qname) = enclosing_type
            && let Some(sym) = self.find_member_on_qualified_type(enc_qname, name, None)
        {
            return Some((ResolvedTarget::WorkspaceSymbol(sym.clone()), tok.range));
        }

        // 4c. Type in workspace `.cs` files (same file, same namespace, imported namespaces, aliases, fallback).
        if let Some(sym) = self.resolve_workspace_type_name(file, name, in_attribute) {
            return Some((ResolvedTarget::WorkspaceSymbol(sym.clone()), tok.range));
        }

        // 4d. Static member imported via `using static`.
        if let Some(sym) = self.find_static_using_member(file, name) {
            return Some((ResolvedTarget::WorkspaceSymbol(sym.clone()), tok.range));
        }
        if let Some(dll_target) = self.find_dll_static_using_member(file, name) {
            return Some((dll_target, tok.range));
        }

        // 4e. Type in loaded `.dll` assemblies (visible namespaces first, then any loaded assembly).
        if let Some((asm_name, ty)) = self.resolve_dll_type_name(file, name, in_attribute) {
            return Some((
                ResolvedTarget::DllType {
                    assembly_name: asm_name,
                    type_info: ty,
                },
                tok.range,
            ));
        }

        None
    }

    fn resolve_in_using_directive(
        &self,
        file: &SourceFile,
        tok: &SyntaxToken,
        ancestors: &[&SyntaxNode],
    ) -> Option<(ResolvedTarget, TextRange)> {
        let using_node = ancestors
            .iter()
            .rev()
            .find(|n| n.kind() == SyntaxKind::UsingDirective)?;
        let using_range = using_node.trimmed_range();
        let info = file.usings.iter().find(|u| u.range == using_range)?;

        match &info.kind {
            UsingKind::Static | UsingKind::Alias { .. } => {
                let (full, short) = simplify_type_name(&info.target);
                if tok.text == short {
                    if let Some(sym) = self
                        .resolve_type_symbols(file, &full)
                        .into_iter()
                        .next()
                    {
                        return Some((ResolvedTarget::WorkspaceSymbol(sym.clone()), tok.range));
                    }
                    if let Some((asm_name, ty)) = self.find_dll_type_by_full_name(&full) {
                        return Some((
                            ResolvedTarget::DllType {
                                assembly_name: asm_name,
                                type_info: ty,
                            },
                            tok.range,
                        ));
                    }
                }
                None
            }
            UsingKind::Namespace => None,
        }
    }

    fn resolve_member_access_rhs(
        &self,
        file: &SourceFile,
        ma: &SyntaxNode,
        tok: &SyntaxToken,
        enclosing_type_qname: Option<&str>,
    ) -> Option<ResolvedTarget> {
        let (receiver, member_name) = split_member_access(ma)?;
        if member_name != tok.text {
            return None;
        }

        // Build local variable environment including previously-inferred `var` types.
        let local_env = self.local_var_env_before(file, tok.range.start);

        // 1. Infer receiver type (instance expression or static type name).
        let inferred_receiver_ty = self
            .infer_expression_type(
                file,
                receiver,
                enclosing_type_qname,
                &local_env,
                tok.range.start,
                0,
            )
            .map(|(t, _)| t);

        let receiver_text = clean_name_or_type(receiver);
        let candidate_type = inferred_receiver_ty.as_deref().unwrap_or(&receiver_text);

        // 2. Look up member on workspace `.cs` type.
        if let Some(sym) = self.find_member_on_type(file, candidate_type, member_name, None) {
            return Some(ResolvedTarget::WorkspaceSymbol(sym.clone()));
        }

        // 3. Look up workspace `.cs` extension method in visible namespaces.
        let visible_ns = self.visible_namespaces_for_file(file);
        for f in self.files.values() {
            for sym in &f.symbols {
                if sym.is_extension
                    && sym.name == member_name
                    && (visible_ns.iter().any(|ns| ns == &sym.namespace)
                        || sym.namespace.is_empty())
                {
                    return Some(ResolvedTarget::WorkspaceSymbol(sym.clone()));
                }
            }
        }

        // 4. Look up member on a loaded `.dll` type (e.g. `Enumerable.Range`, `Point.X`, `string.Split`).
        let mapped_ty = map_builtin_alias_to_bcl(candidate_type).unwrap_or(candidate_type);
        if let Some((asm_name, ty_info)) = self
            .find_dll_type_by_full_name(mapped_ty)
            .or_else(|| self.resolve_dll_type_name(file, mapped_ty, false))
        {
            if let Some(m) = ty_info.methods.iter().find(|m| m.name == member_name) {
                return Some(ResolvedTarget::DllMethod {
                    assembly_name: asm_name,
                    type_info: ty_info.clone(),
                    method_info: m.clone(),
                });
            }
            if let Some(fld) = ty_info.fields.iter().find(|f| f.name == member_name) {
                return Some(ResolvedTarget::DllField {
                    assembly_name: asm_name,
                    type_info: ty_info.clone(),
                    field_info: fld.clone(),
                });
            }
        }

        // 5. Look up extension method in loaded `.dll` assemblies in visible namespaces (e.g. `items.Where(...)`).
        if let Some(target) = self.find_dll_extension_method(&visible_ns, member_name) {
            return Some(target);
        }

        // 6. Fallback: if receiver type could not be resolved, check if there is a unique workspace member.
        if inferred_receiver_ty.is_none() {
            let matches: Vec<&Symbol> = self
                .all_symbols()
                .filter(|s| s.kind.is_member() && s.name == member_name)
                .collect();
            if matches.len() == 1 {
                return Some(ResolvedTarget::WorkspaceSymbol(matches[0].clone()));
            }
        }

        None
    }

    fn local_var_env_before(&self, file: &SourceFile, offset: usize) -> HashMap<String, String> {
        let mut env = HashMap::new();
        for hint in self.var_type_hints(&file.uri) {
            if hint.range.start < offset {
                env.insert(hint.variable_name, hint.inferred_type);
            }
        }
        env
    }

    fn resolve_workspace_type_name(
        &self,
        file: &SourceFile,
        name: &str,
        in_attribute: bool,
    ) -> Option<&Symbol> {
        if let Some(sym) = self.resolve_type_symbols(file, name).into_iter().next() {
            return Some(sym);
        }
        if in_attribute && !name.ends_with("Attribute") {
            let attr_name = format!("{name}Attribute");
            if let Some(sym) = self
                .resolve_type_symbols(file, &attr_name)
                .into_iter()
                .next()
            {
                return Some(sym);
            }
        }
        None
    }

    fn find_dll_type_by_full_name(&self, full_name: &str) -> Option<(String, TypeInfo)> {
        let (clean, _) = simplify_type_name(full_name);
        for asm in &self.assemblies {
            if let Some(ty) = asm.find_type(&clean) {
                return Some((asm.name.clone(), ty.clone()));
            }
        }
        None
    }

    fn resolve_dll_type_name(
        &self,
        file: &SourceFile,
        name: &str,
        in_attribute: bool,
    ) -> Option<(String, TypeInfo)> {
        let (full, short) = simplify_type_name(name);
        if full.contains('.')
            && let Some(found) = self.find_dll_type_by_full_name(&full)
        {
            return Some(found);
        }

        let visible_ns = self.visible_namespaces_for_file(file);
        let names_to_try: Vec<String> = if in_attribute && !short.ends_with("Attribute") {
            vec![short.clone(), format!("{short}Attribute")]
        } else {
            vec![short]
        };

        // 1. Prefer types in visible namespaces.
        for candidate in &names_to_try {
            for ns in &visible_ns {
                for asm in &self.assemblies {
                    if let Some(ty) = asm
                        .types
                        .iter()
                        .find(|t| t.namespace == *ns && t.name == *candidate)
                    {
                        return Some((asm.name.clone(), ty.clone()));
                    }
                }
            }
        }

        // 2. Fallback: match by simple name in any loaded assembly.
        for candidate in &names_to_try {
            for asm in &self.assemblies {
                if let Some(ty) = asm.types.iter().find(|t| t.name == *candidate) {
                    return Some((asm.name.clone(), ty.clone()));
                }
            }
        }

        None
    }

    fn find_dll_static_using_member(
        &self,
        file: &SourceFile,
        member_name: &str,
    ) -> Option<ResolvedTarget> {
        for u in file.usings.iter().chain(self.global_usings()) {
            if u.kind != UsingKind::Static {
                continue;
            }
            if let Some((asm_name, ty_info)) = self.find_dll_type_by_full_name(&u.target) {
                if let Some(m) = ty_info
                    .methods
                    .iter()
                    .find(|m| m.is_static && m.name == member_name)
                {
                    return Some(ResolvedTarget::DllMethod {
                        assembly_name: asm_name,
                        type_info: ty_info.clone(),
                        method_info: m.clone(),
                    });
                }
                if let Some(f) = ty_info
                    .fields
                    .iter()
                    .find(|f| f.is_static && f.name == member_name)
                {
                    return Some(ResolvedTarget::DllField {
                        assembly_name: asm_name,
                        type_info: ty_info.clone(),
                        field_info: f.clone(),
                    });
                }
            }
        }
        None
    }

    fn find_dll_extension_method(
        &self,
        visible_ns: &[String],
        method_name: &str,
    ) -> Option<ResolvedTarget> {
        for ns in visible_ns {
            for asm in &self.assemblies {
                for ty in &asm.types {
                    if ty.namespace != *ns {
                        continue;
                    }
                    if let Some(m) = ty
                        .methods
                        .iter()
                        .find(|m| m.is_extension && m.name == method_name)
                    {
                        return Some(ResolvedTarget::DllMethod {
                            assembly_name: asm.name.clone(),
                            type_info: ty.clone(),
                            method_info: m.clone(),
                        });
                    }
                }
            }
        }
        None
    }

    fn format_workspace_symbol_hover(&self, sym: &Symbol) -> String {
        // For `var` local variables, display the inferred type if available.
        if sym.kind == SymbolKind::LocalVariable
            && sym.declared_type.as_deref() == Some("var")
            && let Some(hint) = self.infer_var_for_symbol(&sym.uri, sym)
        {
            return format!(
                "```csharp\n(local variable) {} {}\n```",
                hint.inferred_type, sym.name
            );
        }

        let tag = if sym.is_extension {
            "extension method"
        } else {
            sym.kind.label()
        };

        let mut out = format!("```csharp\n({tag}) {}\n```", sym.signature_preview);
        if sym.qualified_name != sym.name {
            out.push_str(&format!("\n`{}`", sym.qualified_name));
        }
        out
    }
}

// =============================================================================
// Formatting & CST traversal helpers
// =============================================================================

fn format_dll_type_hover(assembly_name: &str, ty: &TypeInfo) -> String {
    let vis = if ty.is_public { "public " } else { "internal " };
    let kind = if ty.is_interface {
        "interface"
    } else if ty.is_value_type {
        "struct"
    } else if ty.is_static {
        "static class"
    } else {
        "class"
    };
    let generic_suffix = format_generic_arity(ty.generic_arity);
    format!(
        "```csharp\n{vis}{kind} {}{generic_suffix}\n```\nAssembly: `{assembly_name}`",
        ty.full_name
    )
}

fn format_dll_method_hover(assembly_name: &str, ty: &TypeInfo, method: &MethodInfo) -> String {
    let ext_tag = if method.is_extension {
        "(extension) "
    } else {
        ""
    };
    let vis = if method.is_public {
        "public "
    } else {
        "internal "
    };
    let stat = if method.is_static { "static " } else { "" };
    format!(
        "```csharp\n{ext_tag}{vis}{stat}{}.{}(...)\n```\nAssembly: `{assembly_name}`",
        ty.full_name, method.name
    )
}

fn format_dll_field_hover(assembly_name: &str, ty: &TypeInfo, field: &FieldInfo) -> String {
    let vis = if field.is_public {
        "public "
    } else {
        "internal "
    };
    let stat = if field.is_static { "static " } else { "" };
    format!(
        "```csharp\n{vis}{stat}{}.{}\n```\nAssembly: `{assembly_name}`",
        ty.full_name, field.name
    )
}

fn format_generic_arity(arity: u16) -> String {
    match arity {
        0 => String::new(),
        1 => "<T>".to_string(),
        n => {
            let params: Vec<String> = (1..=n).map(|i| format!("T{i}")).collect();
            format!("<{}>", params.join(", "))
        }
    }
}

fn targets_match(a: &ResolvedTarget, b: &ResolvedTarget) -> bool {
    match (a, b) {
        (ResolvedTarget::WorkspaceSymbol(sa), ResolvedTarget::WorkspaceSymbol(sb)) => {
            (sa.uri == sb.uri && sa.selection_range == sb.selection_range)
                || (!sa.kind.is_local()
                    && sa.kind == sb.kind
                    && sa.qualified_name == sb.qualified_name)
        }
        (
            ResolvedTarget::DllType { type_info: ta, .. },
            ResolvedTarget::DllType { type_info: tb, .. },
        ) => ta.full_name == tb.full_name,
        (
            ResolvedTarget::DllMethod {
                type_info: ta,
                method_info: ma,
                ..
            },
            ResolvedTarget::DllMethod {
                type_info: tb,
                method_info: mb,
                ..
            },
        ) => ta.full_name == tb.full_name && ma.name == mb.name,
        (
            ResolvedTarget::DllField {
                type_info: ta,
                field_info: fa,
                ..
            },
            ResolvedTarget::DllField {
                type_info: tb,
                field_info: fb,
                ..
            },
        ) => ta.full_name == tb.full_name && fa.name == fb.name,
        _ => false,
    }
}

fn reference_candidate_names(name: &str, is_type: bool) -> Vec<&str> {
    let mut names = vec![name];
    if is_type
        && let Some(stripped) = name.strip_suffix("Attribute")
        && !stripped.is_empty()
    {
        names.push(stripped);
    }
    names
}

fn find_token_with_ancestors(
    root: &SyntaxNode,
    byte_offset: usize,
) -> Option<(&SyntaxToken, Vec<&SyntaxNode>)> {
    let mut ancestors = Vec::new();
    if let Some(tok) = find_token_rec(root, byte_offset, false, &mut ancestors) {
        if is_ident_like_token(tok) || tok.is_keyword("var") {
            return Some((tok, ancestors));
        }
        // Cursor sits on punctuation like `(` or `;` right after an identifier (`Shout|()`).
        let mut edge_ancestors = Vec::new();
        if let Some(edge_tok) = find_token_rec(root, byte_offset, true, &mut edge_ancestors) {
            return Some((edge_tok, edge_ancestors));
        }
        return Some((tok, ancestors));
    }
    // Ergonomic fallback: cursor immediately after the end of an identifier/keyword (`tok.range.end == byte_offset`).
    ancestors.clear();
    if let Some(tok) = find_token_rec(root, byte_offset, true, &mut ancestors) {
        return Some((tok, ancestors));
    }
    None
}

fn find_token_rec<'a>(
    node: &'a SyntaxNode,
    offset: usize,
    allow_end_edge: bool,
    ancestors: &mut Vec<&'a SyntaxNode>,
) -> Option<&'a SyntaxToken> {
    let r = node.range();
    let in_node = if allow_end_edge {
        r.start <= offset && offset <= r.end
    } else {
        r.contains(offset)
    };
    if !in_node {
        return None;
    }

    ancestors.push(node);
    for child in node.children() {
        match child {
            SyntaxElement::Token(tok) => {
                if tok.kind == SyntaxKind::Eof {
                    continue;
                }
                let hit = if allow_end_edge {
                    (is_ident_like_token(tok) || tok.is_keyword("var"))
                        && tok.range.end == offset
                } else {
                    tok.range.contains(offset)
                };
                if hit {
                    return Some(tok);
                }
            }
            SyntaxElement::Node(child_node) => {
                if let Some(found) = find_token_rec(child_node, offset, allow_end_edge, ancestors) {
                    return Some(found);
                }
            }
        }
    }
    ancestors.pop();
    None
}

fn is_in_namespace_header(tok: &SyntaxToken, ancestors: &[&SyntaxNode]) -> bool {
    let Some(ns_node) = ancestors.iter().rev().find(|n| {
        matches!(
            n.kind(),
            SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration
        )
    }) else {
        return false;
    };

    for child in ns_node.children() {
        match child {
            SyntaxElement::Token(t)
                if matches!(t.kind, SyntaxKind::Semicolon | SyntaxKind::OpenBrace) =>
            {
                return tok.range.end <= t.range.start;
            }
            _ => {}
        }
    }
    false
}

fn find_member_access_for_rhs<'a>(
    tok: &SyntaxToken,
    ancestors: &[&'a SyntaxNode],
) -> Option<&'a SyntaxNode> {
    // Walk from innermost ancestor upward: if the token is inside the RHS of a MemberAccessExpression
    // (and NOT inside its ArgumentList / TypeArgumentList / receiver), return that MemberAccessExpression.
    for (idx, &node) in ancestors.iter().enumerate().rev() {
        if matches!(
            node.kind(),
            SyntaxKind::ArgumentList | SyntaxKind::TypeArgumentList | SyntaxKind::BracketedArgumentList
        ) {
            return None;
        }
        if node.kind() == SyntaxKind::MemberAccessExpression {
            let dot_end = node.children().iter().find_map(|c| match c {
                SyntaxElement::Token(t)
                    if t.kind == SyntaxKind::Dot || t.text == "?." || t.text == "->" =>
                {
                    Some(t.range.end)
                }
                _ => None,
            })?;
            if tok.range.start >= dot_end {
                // Ensure we're looking at the immediate member identifier (or GenericName's identifier),
                // not inside a nested expression.
                let is_direct_rhs = idx + 1 == ancestors.len()
                    || (idx + 2 == ancestors.len()
                        && ancestors[idx + 1].kind() == SyntaxKind::GenericName);
                if is_direct_rhs {
                    return Some(node);
                }
            }
            return None;
        }
    }
    None
}

fn find_enclosing_type_qname(ancestors: &[&SyntaxNode]) -> Option<String> {
    let mut ns = String::new();
    let mut types = Vec::new();

    for &node in ancestors {
        match node.kind() {
            SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration => {
                let mut after_kw = false;
                for child in node.children() {
                    match child {
                        SyntaxElement::Token(t) if t.is_keyword("namespace") => after_kw = true,
                        SyntaxElement::Token(t)
                            if after_kw
                                && matches!(
                                    t.kind,
                                    SyntaxKind::Semicolon | SyntaxKind::OpenBrace
                                ) =>
                        {
                            break;
                        }
                        elem if after_kw => {
                            let part = clean_name_or_type(elem);
                            ns = join_qualified(&ns, &part);
                            break;
                        }
                        _ => {}
                    }
                }
            }
            SyntaxKind::ClassDeclaration
            | SyntaxKind::StructDeclaration
            | SyntaxKind::RecordDeclaration
            | SyntaxKind::InterfaceDeclaration
            | SyntaxKind::EnumDeclaration => {
                if let Some(name) = extract_decl_type_name(node) {
                    types.push(name);
                }
            }
            _ => {}
        }
    }

    if types.is_empty() {
        None
    } else {
        let mut parts = Vec::new();
        if !ns.is_empty() {
            parts.push(ns.as_str());
        }
        for t in &types {
            parts.push(t.as_str());
        }
        Some(parts.join("."))
    }
}

fn extract_decl_type_name(node: &SyntaxNode) -> Option<String> {
    let mut saw_kw = false;
    for tok in node.child_tokens() {
        if !saw_kw {
            if tok.kind.is_keyword()
                && matches!(
                    tok.text.as_str(),
                    "class" | "struct" | "record" | "interface" | "enum"
                )
            {
                saw_kw = true;
            }
            continue;
        }
        if tok.is_keyword("class") || tok.is_keyword("struct") {
            continue;
        }
        if is_ident_like_token(tok) {
            return Some(tok.text.clone());
        }
    }
    None
}

fn map_builtin_alias_to_bcl(ty: &str) -> Option<&'static str> {
    match ty.trim().trim_end_matches('?') {
        "string" => Some("System.String"),
        "int" => Some("System.Int32"),
        "long" => Some("System.Int64"),
        "short" => Some("System.Int16"),
        "byte" => Some("System.Byte"),
        "sbyte" => Some("System.SByte"),
        "uint" => Some("System.UInt32"),
        "ulong" => Some("System.UInt64"),
        "ushort" => Some("System.UInt16"),
        "bool" => Some("System.Boolean"),
        "char" => Some("System.Char"),
        "float" => Some("System.Single"),
        "double" => Some("System.Double"),
        "decimal" => Some("System.Decimal"),
        "object" => Some("System.Object"),
        _ => None,
    }
}
