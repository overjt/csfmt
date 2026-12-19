use std::collections::HashMap;

use csfmt_metadata::TypeInfo;
use csfmt_syntax::{SyntaxElement, SyntaxKind, SyntaxNode, SyntaxToken, TextRange};

use crate::index::{
    SourceFile, Symbol, SymbolKind, UsingKind, WorkspaceIndex, clean_name_or_type,
    is_ident_like_token, join_qualified, simplify_type_name, strip_verbatim_prefix,
};

const MAX_INFER_DEPTH: usize = 16;

/// Type inference hint for an implicitly-typed `var` declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VarTypeHint {
    pub variable_name: String,
    pub inferred_type: String,
    /// `true` when the type is syntactically apparent on the right-hand side
    /// (e.g. `new Foo()`, `(Foo)x`, `x as Foo`, literals, `default(Foo)`, `typeof(Foo)`, `nameof(...)`).
    /// `false` when inferred indirectly (e.g. from a method return type or member access).
    pub is_apparent: bool,
    /// Byte range of the `var` keyword token.
    pub range: TextRange,
    /// 1-indexed line number of `var`.
    pub line: usize,
    /// 1-indexed column number of `var`.
    pub column: usize,
}

impl WorkspaceIndex {
    /// Returns inferred type hints for all `var` declarations in `uri`.
    pub fn var_type_hints(&self, uri: &str) -> Vec<VarTypeHint> {
        let Some(file) = self.files.get(uri) else {
            return Vec::new();
        };

        let mut collector = VarHintCollector {
            index: self,
            file,
            hints: Vec::new(),
        };
        let mut local_env = HashMap::new();
        collector.visit_node(file.parse.syntax(), "", &[], &mut local_env);
        collector.hints
    }

    /// Infers the type of a specific `var` local variable in `uri` (by its `selection_range` or `var` token range).
    pub(crate) fn infer_var_for_symbol(&self, uri: &str, sym: &Symbol) -> Option<VarTypeHint> {
        let hints = self.var_type_hints(uri);
        // Match by variable name + same declaration range.
        hints
            .into_iter()
            .find(|h| h.variable_name == sym.name && sym.range.contains(h.range.start))
    }

    /// Infers `(inferred_type, is_apparent)` for an arbitrary expression element within `file`.
    pub(crate) fn infer_expression_type(
        &self,
        file: &SourceFile,
        expr: &SyntaxElement,
        enclosing_type_qname: Option<&str>,
        local_env: &HashMap<String, String>,
        at_offset: usize,
        depth: usize,
    ) -> Option<(String, bool)> {
        if depth >= MAX_INFER_DEPTH {
            return None;
        }

        match expr {
            SyntaxElement::Token(tok) => self.infer_token_expr_type(
                file,
                tok,
                enclosing_type_qname,
                local_env,
                at_offset,
            ),
            SyntaxElement::Node(node) => self.infer_node_expr_type(
                file,
                node,
                enclosing_type_qname,
                local_env,
                at_offset,
                depth,
            ),
        }
    }

    fn infer_token_expr_type(
        &self,
        file: &SourceFile,
        tok: &SyntaxToken,
        enclosing_type_qname: Option<&str>,
        local_env: &HashMap<String, String>,
        at_offset: usize,
    ) -> Option<(String, bool)> {
        match tok.kind {
            SyntaxKind::StringLiteral => {
                if tok.text.ends_with("u8") || tok.text.ends_with("U8") {
                    Some(("ReadOnlySpan<byte>".to_string(), true))
                } else {
                    Some(("string".to_string(), true))
                }
            }
            SyntaxKind::CharLiteral => Some(("char".to_string(), true)),
            SyntaxKind::NumericLiteral => {
                Some((infer_numeric_literal_type(&tok.text).to_string(), true))
            }
            SyntaxKind::Keyword if tok.text == "true" || tok.text == "false" => {
                Some(("bool".to_string(), true))
            }
            SyntaxKind::Keyword if tok.text == "this" => {
                enclosing_type_qname.map(|q| (short_name(q).to_string(), false))
            }
            SyntaxKind::Identifier | SyntaxKind::ContextualKeyword => {
                self.resolve_value_identifier_type(
                    file,
                    strip_verbatim_prefix(&tok.text),
                    enclosing_type_qname,
                    local_env,
                    at_offset,
                )
                .map(|ty| (ty, false))
            }
            _ => None,
        }
    }

    fn infer_node_expr_type(
        &self,
        file: &SourceFile,
        node: &SyntaxNode,
        enclosing_type_qname: Option<&str>,
        local_env: &HashMap<String, String>,
        at_offset: usize,
        depth: usize,
    ) -> Option<(String, bool)> {
        match node.kind() {
            // `(expr)` / `checked(expr)` / `unchecked(expr)` -> unwrap
            SyntaxKind::ParenthesizedExpression => {
                let inner = node.children().iter().find(|c| {
                    !matches!(
                        c,
                        SyntaxElement::Token(t)
                            if matches!(t.kind, SyntaxKind::OpenParen | SyntaxKind::CloseParen)
                                || t.is_keyword("checked")
                                || t.is_keyword("unchecked")
                    )
                })?;
                self.infer_expression_type(
                    file,
                    inner,
                    enclosing_type_qname,
                    local_env,
                    at_offset,
                    depth + 1,
                )
            }

            // `new Foo(...)` / `new Foo<T>(...)` / `new Foo { ... }`
            SyntaxKind::ObjectCreationExpression => {
                let second = node.children().get(1)?;
                if matches!(
                    second,
                    SyntaxElement::Node(n)
                        if matches!(
                            n.kind(),
                            SyntaxKind::ArgumentList | SyntaxKind::InitializerExpression
                        )
                ) {
                    // Target-typed `new(...)` has no self-contained type on its own.
                    return None;
                }
                let ty = clean_name_or_type(second);
                if ty.is_empty() {
                    None
                } else {
                    Some((ty, true))
                }
            }

            // `new int[10]` / `new string[] { "a" }` / `new[] { 1, 2 }`
            SyntaxKind::ArrayCreationExpression => {
                let second = node.children().get(1)?;
                match second {
                    SyntaxElement::Node(n) if n.kind() == SyntaxKind::ArrayType => {
                        Some((clean_name_or_type(second), true))
                    }
                    SyntaxElement::Token(t) if t.kind == SyntaxKind::OpenBracket => {
                        // Implicitly-typed array: `new[] { 1, 2 }`
                        let init = node.first_child_by_kind(SyntaxKind::InitializerExpression)?;
                        let first_elem = init.children().iter().find(|c| {
                            !matches!(
                                c,
                                SyntaxElement::Token(tok)
                                    if matches!(
                                        tok.kind,
                                        SyntaxKind::OpenBrace
                                            | SyntaxKind::CloseBrace
                                            | SyntaxKind::Comma
                                    )
                            )
                        })?;
                        let (elem_ty, _) = self.infer_expression_type(
                            file,
                            first_elem,
                            enclosing_type_qname,
                            local_env,
                            at_offset,
                            depth + 1,
                        )?;
                        Some((format!("{elem_ty}[]"), false))
                    }
                    other => {
                        let base_ty = clean_name_or_type(other);
                        if base_ty.is_empty() {
                            None
                        } else if base_ty.ends_with(']') {
                            Some((base_ty, true))
                        } else {
                            Some((format!("{base_ty}[]"), true))
                        }
                    }
                }
            }

            // `(Foo)expr`
            SyntaxKind::CastExpression => {
                let ty_elem = node.children().get(1)?;
                let ty = clean_name_or_type(ty_elem);
                if ty.is_empty() {
                    None
                } else {
                    Some((ty, true))
                }
            }

            // `expr as Foo`, comparisons, `is`, `??`, numeric/bitwise/shift operators
            SyntaxKind::BinaryExpression => {
                let children = node.children();
                if children.len() >= 3
                    && let SyntaxElement::Token(op) = &children[1]
                {
                    if op.is_keyword("as") {
                        let ty = clean_name_or_type(&children[2]);
                        return if ty.is_empty() { None } else { Some((ty, true)) };
                    }
                    if op.is_keyword("is")
                        || matches!(
                            op.text.as_str(),
                            "==" | "!=" | "<" | ">" | "<=" | ">=" | "&&" | "||"
                        )
                    {
                        return Some(("bool".to_string(), false));
                    }
                    if op.text == "??" {
                        return self
                            .infer_expression_type(
                                file,
                                &children[0],
                                enclosing_type_qname,
                                local_env,
                                at_offset,
                                depth + 1,
                            )
                            .map(|(ty, _)| (ty.trim_end_matches('?').to_string(), false))
                            .or_else(|| {
                                self.infer_expression_type(
                                    file,
                                    &children[2],
                                    enclosing_type_qname,
                                    local_env,
                                    at_offset,
                                    depth + 1,
                                )
                                .map(|(ty, _)| (ty, false))
                            });
                    }
                    if matches!(
                        op.text.as_str(),
                        "+" | "-" | "*" | "/" | "%" | "&" | "|" | "^" | "<<" | ">>" | ">>>"
                    ) {
                        let lhs = self
                            .infer_expression_type(
                                file,
                                &children[0],
                                enclosing_type_qname,
                                local_env,
                                at_offset,
                                depth + 1,
                            )
                            .map(|(t, _)| t);
                        let rhs = self
                            .infer_expression_type(
                                file,
                                &children[2],
                                enclosing_type_qname,
                                local_env,
                                at_offset,
                                depth + 1,
                            )
                            .map(|(t, _)| t);
                        return infer_binary_operator_type(
                            op.text.as_str(),
                            lhs.as_deref(),
                            rhs.as_deref(),
                        )
                        .map(|t| (t, false));
                    }
                }
                None
            }

            // `-123`, `+1.5f`, `!flag`, `~mask`, `++x`, `--x`
            SyntaxKind::PrefixUnaryExpression => {
                let op = node.children().first().and_then(SyntaxElement::as_token)?;
                if op.text == "!" {
                    return Some(("bool".to_string(), true));
                }
                if matches!(op.text.as_str(), "-" | "+" | "~" | "++" | "--")
                    && let Some(operand) = node.children().get(1)
                {
                    return self.infer_expression_type(
                        file,
                        operand,
                        enclosing_type_qname,
                        local_env,
                        at_offset,
                        depth + 1,
                    );
                }
                None
            }

            // `expr!` (null-forgiving), `x++`, `x--`
            SyntaxKind::PostfixUnaryExpression => {
                let operand = node.children().first()?;
                let op = node.children().get(1).and_then(SyntaxElement::as_token)?;
                let (ty, is_apparent) = self.infer_expression_type(
                    file,
                    operand,
                    enclosing_type_qname,
                    local_env,
                    at_offset,
                    depth + 1,
                )?;
                if op.text == "!" {
                    Some((ty.trim_end_matches('?').to_string(), is_apparent))
                } else if matches!(op.text.as_str(), "++" | "--") {
                    Some((ty, false))
                } else {
                    None
                }
            }

            // `default(Foo)`
            SyntaxKind::DefaultExpression => {
                // Children: `[Token("default"), Token("("), type_elem, Token(")")]`
                if node.children().len() >= 3 {
                    let ty = clean_name_or_type(&node.children()[2]);
                    if !ty.is_empty() && ty != ")" {
                        return Some((ty, true));
                    }
                }
                None
            }

            // `typeof(Foo)` -> `Type`, `sizeof(Foo)` -> `int`
            SyntaxKind::TypeOfExpression => {
                let kw = node.first_token()?;
                if kw.is_keyword("sizeof") {
                    Some(("int".to_string(), true))
                } else {
                    Some(("Type".to_string(), true))
                }
            }

            // `nameof(...)` -> `string`
            SyntaxKind::NameOfExpression => Some(("string".to_string(), true)),

            // `await expr` -> unwrap `Task<T>` / `ValueTask<T>` / `ConfiguredTaskAwaitable<T>` / `ConfiguredValueTaskAwaitable<T>`
            SyntaxKind::AwaitExpression => {
                let operand = node.children().get(1)?;
                let (inner_ty, _) = self.infer_expression_type(
                    file,
                    operand,
                    enclosing_type_qname,
                    local_env,
                    at_offset,
                    depth + 1,
                )?;
                unwrap_task_type(&inner_ty).map(|t| (t, false))
            }

            // `cond ? a : b` (handles target-typed `cond ? null : new Foo()` / `cond ? new() : new Foo()`)
            SyntaxKind::ConditionalExpression => {
                let when_true = node.children().get(2).and_then(|e| {
                    self.infer_expression_type(
                        file,
                        e,
                        enclosing_type_qname,
                        local_env,
                        at_offset,
                        depth + 1,
                    )
                });
                let when_false = node.children().get(4).and_then(|e| {
                    self.infer_expression_type(
                        file,
                        e,
                        enclosing_type_qname,
                        local_env,
                        at_offset,
                        depth + 1,
                    )
                });
                match (when_true, when_false) {
                    (Some((t, _)), _) => Some((t, false)),
                    (None, Some((f, _))) => Some((f, false)),
                    (None, None) => None,
                }
            }

            // `expr switch { pat => val, ... }` -> infer from arm value expressions
            SyntaxKind::SwitchExpression => {
                for arm in node.children_by_kind(SyntaxKind::SwitchExpressionArm) {
                    let children = arm.children();
                    if let Some(arrow_idx) = children
                        .iter()
                        .position(|c| matches!(c, SyntaxElement::Token(t) if t.text == "=>"))
                        && let Some(arm_expr) = children.get(arrow_idx + 1)
                        && let Some((ty, _)) = self.infer_expression_type(
                            file,
                            arm_expr,
                            enclosing_type_qname,
                            local_env,
                            at_offset,
                            depth + 1,
                        )
                    {
                        return Some((ty, false));
                    }
                }
                None
            }

            // `arr[i]`, `list[i]`, `dict[k]`, `str[i]`
            SyntaxKind::ElementAccessExpression => {
                let receiver = node.children().first()?;
                let (recv_ty, _) = self.infer_expression_type(
                    file,
                    receiver,
                    enclosing_type_qname,
                    local_env,
                    at_offset,
                    depth + 1,
                )?;
                extract_indexer_element_type(&recv_ty).map(|t| (t, false))
            }

            // `callee(...)`
            SyntaxKind::InvocationExpression => self.infer_invocation_type(
                file,
                node,
                enclosing_type_qname,
                local_env,
                at_offset,
                depth,
            ),

            // `receiver.Member` (property / field / enum member)
            SyntaxKind::MemberAccessExpression => self.infer_member_access_type(
                file,
                node,
                enclosing_type_qname,
                local_env,
                at_offset,
                depth,
            ),

            // `expr with { ... }`
            SyntaxKind::WithExpression => {
                let lhs = node.children().first()?;
                self.infer_expression_type(
                    file,
                    lhs,
                    enclosing_type_qname,
                    local_env,
                    at_offset,
                    depth + 1,
                )
                .map(|(ty, _)| (ty, false))
            }

            _ => None,
        }
    }

    fn infer_invocation_type(
        &self,
        file: &SourceFile,
        inv: &SyntaxNode,
        enclosing_type_qname: Option<&str>,
        local_env: &HashMap<String, String>,
        at_offset: usize,
        depth: usize,
    ) -> Option<(String, bool)> {
        let callee = inv.children().first()?;
        let arg_exprs = extract_invocation_arg_exprs(inv);

        match callee {
            SyntaxElement::Node(ma) if ma.kind() == SyntaxKind::MemberAccessExpression => {
                let (receiver, member_name, type_args) = split_member_access_with_type_args(ma)?;

                // 0. Direct `this.Method(...)` inside a (potentially partial or nested) type.
                if is_this_token(receiver)
                    && let Some(enc) = enclosing_type_qname
                    && let Some(method_sym) = self.find_member_on_qualified_type(
                        enc,
                        member_name,
                        Some(SymbolKind::Method),
                    )
                    && let Some(ret) = method_sym.declared_type.as_ref()
                    && ret != "void"
                {
                    return Some((ret.clone(), false));
                }

                // 1. Try to infer the receiver type (instance expression or static type name).
                let inferred_instance_ty = self
                    .infer_expression_type(
                        file,
                        receiver,
                        enclosing_type_qname,
                        local_env,
                        at_offset,
                        depth + 1,
                    )
                    .map(|(t, _)| t);

                let receiver_text = clean_name_or_type(receiver);
                let resolved_static_type = if inferred_instance_ty.is_none() {
                    self.resolve_static_receiver_name(file, &receiver_text)
                } else {
                    None
                };

                let receiver_ty = inferred_instance_ty
                    .as_deref()
                    .or(resolved_static_type.as_deref());

                // 2. Workspace `.cs` type method (including across `partial` declarations).
                if let Some(recv_ty) = receiver_ty
                    && let Some(method_sym) =
                        self.find_member_on_type(file, recv_ty, member_name, Some(SymbolKind::Method))
                    && let Some(ret) = method_sym.declared_type.as_ref()
                    && ret != "void"
                {
                    return Some((ret.clone(), false));
                }

                // 3. Well-known BCL static factory/utility methods (e.g. `Task.FromResult`, `Array.Empty<T>`,
                //    `Enumerable.Empty<T>`, `Guid.NewGuid`, `string.Format`, `Math.Sqrt`, loaded `.dll` types).
                if inferred_instance_ty.is_none()
                    && let Some(bcl_ret) = self.infer_bcl_static_invocation(
                        file,
                        resolved_static_type.as_deref().unwrap_or(&receiver_text),
                        member_name,
                        &type_args,
                        &arg_exprs,
                        enclosing_type_qname,
                        local_env,
                        at_offset,
                        depth,
                    )
                {
                    return Some((bcl_ret, false));
                }

                // 4. Well-known BCL instance & LINQ extension methods (e.g. `.ConfigureAwait`, `.ToString`,
                //    `.Where`, `.ToList`, `.FirstOrDefault`, `string.Trim`, etc.).
                if let Some(bcl_inst_ret) = infer_bcl_instance_or_linq_invocation(
                    inferred_instance_ty.as_deref(),
                    member_name,
                    &type_args,
                ) {
                    return Some((bcl_inst_ret, false));
                }

                // 5. Workspace `.cs` extension methods visible to this file.
                if let Some(ext_ret) = self.find_extension_method_return_type(file, member_name)
                    && ext_ret != "void"
                {
                    return Some((ext_ret, false));
                }

                // 6. Fallback: if all workspace methods named `member_name` share a unique non-void return type.
                let matching_returns: Vec<&str> = self
                    .all_symbols()
                    .filter(|s| s.kind == SymbolKind::Method && s.name == member_name)
                    .filter_map(|s| s.declared_type.as_deref())
                    .filter(|r| *r != "void")
                    .collect();
                if let Some(&first) = matching_returns.first()
                    && matching_returns.iter().all(|&r| r == first)
                {
                    return Some((first.to_string(), false));
                }

                None
            }
            // Direct invocation: `GetUser()` or `GetUser<T>()`
            other => {
                let (method_name, type_args) = direct_callable_name_and_type_args(other)?;
                // 1. Local function in scope.
                if let Some(local_fn) = find_scoped_symbol(file, method_name, at_offset)
                    && local_fn.kind == SymbolKind::LocalFunction
                    && let Some(ret) = &local_fn.declared_type
                    && ret != "void"
                {
                    return Some((ret.clone(), false));
                }
                // 2. Method in enclosing type (including all `partial` parts and outer enclosing types).
                if let Some(enc) = enclosing_type_qname {
                    for candidate_enc in enclosing_qname_ancestors(enc) {
                        if let Some(sym) = self.find_member_on_qualified_type(
                            candidate_enc,
                            method_name,
                            Some(SymbolKind::Method),
                        ) && let Some(ret) = &sym.declared_type
                            && ret != "void"
                        {
                            return Some((ret.clone(), false));
                        }
                    }
                }
                // 3. Static method imported via `using static` (workspace `.cs`).
                if let Some(sym) = self.find_static_using_member(file, method_name)
                    && sym.kind == SymbolKind::Method
                    && let Some(ret) = &sym.declared_type
                    && ret != "void"
                {
                    return Some((ret.clone(), false));
                }
                // 4. Static method imported via `using static` (known BCL / loaded `.dll`, e.g. `using static System.Math; Sqrt(PI)`).
                for u in file.usings.iter().chain(self.global_usings()) {
                    if u.kind != UsingKind::Static {
                        continue;
                    }
                    if let Some(ret) = self.infer_bcl_static_invocation(
                        file,
                        &u.target,
                        method_name,
                        &type_args,
                        &arg_exprs,
                        enclosing_type_qname,
                        local_env,
                        at_offset,
                        depth,
                    ) {
                        return Some((ret, false));
                    }
                }
                None
            }
        }
    }

    fn infer_member_access_type(
        &self,
        file: &SourceFile,
        ma: &SyntaxNode,
        enclosing_type_qname: Option<&str>,
        local_env: &HashMap<String, String>,
        at_offset: usize,
        depth: usize,
    ) -> Option<(String, bool)> {
        let (receiver, member_name) = split_member_access(ma)?;

        // 0. Direct `this.Prop` / `this._field` inside a (potentially partial/nested) type.
        if is_this_token(receiver)
            && let Some(enc) = enclosing_type_qname
            && let Some(member) = self.find_member_on_qualified_type(enc, member_name, None)
            && let Some(ty) = member.declared_type.as_ref()
        {
            return Some((ty.clone(), false));
        }

        let inferred_instance_ty = self
            .infer_expression_type(
                file,
                receiver,
                enclosing_type_qname,
                local_env,
                at_offset,
                depth + 1,
            )
            .map(|(t, _)| t);

        let receiver_text = clean_name_or_type(receiver);
        let resolved_static_type = if inferred_instance_ty.is_none() {
            self.resolve_static_receiver_name(file, &receiver_text)
        } else {
            None
        };

        let receiver_ty = inferred_instance_ty
            .as_deref()
            .or(resolved_static_type.as_deref());

        // 1. Workspace `.cs` member (field / property / enum member, including `partial` parts).
        if let Some(recv_ty) = receiver_ty
            && let Some(member) = self.find_member_on_type(file, recv_ty, member_name, None)
            && let Some(ty) = member.declared_type.as_ref()
        {
            return Some((ty.clone(), false));
        }

        // 2. BCL static property/field or loaded `.dll` enum member.
        if inferred_instance_ty.is_none() {
            let static_name = resolved_static_type.as_deref().unwrap_or(&receiver_text);
            if let Some(ty) = self.infer_bcl_static_member(file, static_name, member_name) {
                return Some((ty, false));
            }
        }

        // 3. Well-known BCL instance property (e.g. `str.Length`, `list.Count`, `span.IsEmpty`, `ex.Message`).
        if let Some(recv_ty) = inferred_instance_ty.as_deref()
            && let Some(ty) = infer_bcl_instance_property(recv_ty, member_name)
        {
            return Some((ty, false));
        }

        None
    }

    #[allow(clippy::too_many_arguments)]
    fn infer_bcl_static_invocation(
        &self,
        file: &SourceFile,
        receiver_type: &str,
        method_name: &str,
        type_args: &[String],
        arg_exprs: &[&SyntaxElement],
        enclosing_type_qname: Option<&str>,
        local_env: &HashMap<String, String>,
        at_offset: usize,
        depth: usize,
    ) -> Option<String> {
        let canonical = self.canonicalize_bcl_type_name(file, receiver_type);
        let short = canonical.rsplit('.').next().unwrap_or(canonical.as_str());

        let infer_arg = |idx: usize| -> Option<String> {
            let arg = *arg_exprs.get(idx)?;
            self.infer_expression_type(
                file,
                arg,
                enclosing_type_qname,
                local_env,
                at_offset,
                depth + 1,
            )
            .map(|(t, _)| t)
        };

        match (short, method_name) {
            // `Task` / `ValueTask`
            ("Task", "FromResult") => {
                let inner = type_args.first().cloned().or_else(|| infer_arg(0))?;
                Some(format!("Task<{inner}>"))
            }
            ("ValueTask", "FromResult") => {
                let inner = type_args.first().cloned().or_else(|| infer_arg(0))?;
                Some(format!("ValueTask<{inner}>"))
            }
            ("Task", "FromException" | "FromCanceled") => {
                if let Some(t) = type_args.first() {
                    Some(format!("Task<{t}>"))
                } else {
                    Some("Task".to_string())
                }
            }
            ("Task", "Delay" | "Yield") => Some("Task".to_string()),
            ("Task", "WhenAll") => {
                if let Some(t) = type_args.first() {
                    Some(format!("Task<{t}[]>"))
                } else {
                    Some("Task".to_string())
                }
            }
            ("Task", "Run") => type_args.first().map(|t| format!("Task<{t}>")),

            // `Array`
            ("Array", "Empty") => {
                let t = type_args.first()?;
                Some(format!("{t}[]"))
            }

            // `Enumerable`
            ("Enumerable", "Empty") => {
                let t = type_args.first()?;
                Some(format!("IEnumerable<{t}>"))
            }
            ("Enumerable", "Range") => Some("IEnumerable<int>".to_string()),
            ("Enumerable", "Repeat") => {
                let t = type_args.first().cloned().or_else(|| infer_arg(0))?;
                Some(format!("IEnumerable<{t}>"))
            }

            // `string` / `String`
            ("string" | "String", "Format" | "Join" | "Concat" | "Intern" | "Create") => {
                Some("string".to_string())
            }
            (
                "string" | "String",
                "IsNullOrEmpty" | "IsNullOrWhiteSpace" | "Equals" | "ReferenceEquals",
            ) => Some("bool".to_string()),
            ("string" | "String", "Compare" | "CompareOrdinal") => Some("int".to_string()),

            // `Guid`
            ("Guid", "NewGuid" | "Parse" | "ParseExact" | "CreateVersion7") => {
                Some("Guid".to_string())
            }
            ("Guid", "TryParse" | "TryParseExact") => Some("bool".to_string()),

            // `DateTime` / `DateTimeOffset` / `TimeSpan`
            ("DateTime", "Parse" | "ParseExact" | "SpecifyKind" | "FromBinary" | "FromFileTime") => {
                Some("DateTime".to_string())
            }
            (
                "DateTimeOffset",
                "Parse" | "ParseExact" | "FromUnixTimeSeconds" | "FromUnixTimeMilliseconds",
            ) => Some("DateTimeOffset".to_string()),
            (
                "TimeSpan",
                "FromTicks"
                | "FromMilliseconds"
                | "FromSeconds"
                | "FromMinutes"
                | "FromHours"
                | "FromDays"
                | "Parse"
                | "ParseExact",
            ) => Some("TimeSpan".to_string()),
            ("DateTime" | "DateTimeOffset" | "TimeSpan", "TryParse" | "TryParseExact") => {
                Some("bool".to_string())
            }

            // `Math` / `MathF`
            ("Math", "Abs" | "Min" | "Max" | "Clamp" | "Sign") => {
                if method_name == "Sign" {
                    Some("int".to_string())
                } else {
                    infer_arg(0)
                }
            }
            (
                "Math",
                "Sqrt"
                | "Pow"
                | "Sin"
                | "Cos"
                | "Tan"
                | "Log"
                | "Log10"
                | "Log2"
                | "Exp"
                | "Floor"
                | "Ceiling"
                | "Round"
                | "Truncate",
            ) => Some("double".to_string()),
            ("MathF", "Abs" | "Min" | "Max" | "Clamp" | "Sqrt" | "Pow" | "Floor" | "Ceiling") => {
                Some("float".to_string())
            }

            // `Path` / `File` / `Directory` / `Environment`
            (
                "Path",
                "Combine"
                | "Join"
                | "GetFileName"
                | "GetFileNameWithoutExtension"
                | "GetDirectoryName"
                | "GetExtension"
                | "GetFullPath"
                | "GetTempPath"
                | "GetTempFileName"
                | "ChangeExtension",
            ) => Some("string".to_string()),
            ("Path", "HasExtension" | "IsPathRooted" | "IsPathFullyQualified") => {
                Some("bool".to_string())
            }
            ("File", "ReadAllText") => Some("string".to_string()),
            ("File", "ReadAllTextAsync") => Some("Task<string>".to_string()),
            ("File", "ReadAllBytes") => Some("byte[]".to_string()),
            ("File", "ReadAllBytesAsync") => Some("Task<byte[]>".to_string()),
            ("File", "ReadAllLines") => Some("string[]".to_string()),
            ("File", "ReadAllLinesAsync") => Some("Task<string[]>".to_string()),
            ("File", "Exists") => Some("bool".to_string()),
            ("Directory", "Exists") => Some("bool".to_string()),
            ("Directory", "GetFiles" | "GetDirectories" | "GetFileSystemEntries") => {
                Some("string[]".to_string())
            }
            ("Directory", "GetCurrentDirectory") => Some("string".to_string()),
            ("Environment", "GetEnvironmentVariable") => Some("string?".to_string()),

            // `Convert`
            ("Convert", "ToInt32") => Some("int".to_string()),
            ("Convert", "ToInt64") => Some("long".to_string()),
            ("Convert", "ToInt16") => Some("short".to_string()),
            ("Convert", "ToByte") => Some("byte".to_string()),
            ("Convert", "ToDouble") => Some("double".to_string()),
            ("Convert", "ToSingle") => Some("float".to_string()),
            ("Convert", "ToDecimal") => Some("decimal".to_string()),
            ("Convert", "ToBoolean") => Some("bool".to_string()),
            ("Convert", "ToString" | "ToBase64String") => Some("string".to_string()),
            ("Convert", "FromBase64String") => Some("byte[]".to_string()),

            // Primitive `Parse` / `TryParse`
            (
                prim @ ("int" | "Int32" | "long" | "Int64" | "short" | "Int16" | "byte" | "Byte"
                | "sbyte" | "SByte" | "uint" | "UInt32" | "ulong" | "UInt64" | "ushort"
                | "UInt16" | "float" | "Single" | "double" | "Double" | "decimal" | "Decimal"
                | "bool" | "Boolean" | "char" | "Char"),
                "Parse",
            ) => Some(normalize_primitive_name(prim).to_string()),
            (
                "int" | "Int32" | "long" | "Int64" | "short" | "Int16" | "byte" | "Byte"
                | "sbyte" | "SByte" | "uint" | "UInt32" | "ulong" | "UInt64" | "ushort"
                | "UInt16" | "float" | "Single" | "double" | "Double" | "decimal" | "Decimal"
                | "bool" | "Boolean" | "char" | "Char" | "Enum",
                "TryParse",
            ) => Some("bool".to_string()),
            ("Enum", "Parse") => type_args.first().cloned(),
            ("Enum", "GetValues") => type_args.first().map(|t| format!("{t}[]")),
            ("Enum", "GetNames") => Some("string[]".to_string()),
            ("Enum", "GetName") => Some("string?".to_string()),
            ("Enum", "IsDefined") => Some("bool".to_string()),

            // `HashCode`
            ("HashCode", "Combine") => Some("int".to_string()),

            // `Immutable*`
            ("ImmutableArray", "Create") => type_args
                .first()
                .cloned()
                .or_else(|| infer_arg(0))
                .map(|t| format!("ImmutableArray<{t}>")),
            ("ImmutableList", "Create") => type_args
                .first()
                .cloned()
                .or_else(|| infer_arg(0))
                .map(|t| format!("ImmutableList<{t}>")),
            ("ImmutableHashSet", "Create") => type_args
                .first()
                .cloned()
                .or_else(|| infer_arg(0))
                .map(|t| format!("ImmutableHashSet<{t}>")),
            ("ImmutableDictionary", "Create") if type_args.len() == 2 => Some(format!(
                "ImmutableDictionary<{}, {}>",
                type_args[0], type_args[1]
            )),

            // `Activator`, `JsonSerializer`, `Regex`
            ("Activator", "CreateInstance") => type_args.first().cloned(),
            ("JsonSerializer", "Serialize") => Some("string".to_string()),
            ("JsonSerializer", "Deserialize") => type_args.first().map(|t| format!("{t}?")),
            ("Regex", "IsMatch") => Some("bool".to_string()),
            ("Regex", "Replace") => Some("string".to_string()),

            _ => None,
        }
    }

    fn infer_bcl_static_member(
        &self,
        file: &SourceFile,
        receiver_type: &str,
        member_name: &str,
    ) -> Option<String> {
        let canonical = self.canonicalize_bcl_type_name(file, receiver_type);
        let (clean_full, short) = simplify_type_name(&canonical);

        // 1. Check loaded `.dll` enums (e.g. `StringComparison.OrdinalIgnoreCase`, `DayOfWeek.Monday`).
        if let Some(ty_info) = self.find_loaded_dll_type(file, &clean_full, &short)
            && is_dll_enum(&ty_info)
            && ty_info
                .fields
                .iter()
                .any(|f| f.is_static && f.name == member_name)
        {
            return Some(ty_info.name);
        }

        // 2. Well-known BCL static properties/fields.
        match (short.as_str(), member_name) {
            ("string" | "String", "Empty") => Some("string".to_string()),
            ("Guid", "Empty") => Some("Guid".to_string()),
            ("DateTime", "Now" | "UtcNow" | "Today" | "MinValue" | "MaxValue" | "UnixEpoch") => {
                Some("DateTime".to_string())
            }
            ("DateTimeOffset", "Now" | "UtcNow" | "MinValue" | "MaxValue" | "UnixEpoch") => {
                Some("DateTimeOffset".to_string())
            }
            ("TimeSpan", "Zero" | "MinValue" | "MaxValue") => Some("TimeSpan".to_string()),
            ("CancellationToken", "None") => Some("CancellationToken".to_string()),
            ("Task", "CompletedTask") => Some("Task".to_string()),
            ("ValueTask", "CompletedTask") => Some("ValueTask".to_string()),
            ("Math", "PI" | "E" | "Tau") => Some("double".to_string()),
            ("MathF", "PI" | "E" | "Tau") => Some("float".to_string()),
            (
                "Environment",
                "NewLine" | "MachineName" | "CurrentDirectory" | "UserName" | "CommandLine",
            ) => Some("string".to_string()),
            ("Environment", "ProcessorCount" | "ProcessId" | "TickCount" | "ExitCode") => {
                Some("int".to_string())
            }
            ("Environment", "TickCount64") => Some("long".to_string()),
            (
                "CultureInfo",
                "InvariantCulture"
                | "CurrentCulture"
                | "CurrentUICulture"
                | "InstalledUICulture",
            ) => Some("CultureInfo".to_string()),
            (
                "StringComparer",
                "Ordinal"
                | "OrdinalIgnoreCase"
                | "CurrentCulture"
                | "CurrentCultureIgnoreCase"
                | "InvariantCulture"
                | "InvariantCultureIgnoreCase",
            ) => Some("StringComparer".to_string()),
            ("Encoding", "UTF8" | "ASCII" | "Unicode" | "UTF32" | "Latin1" | "Default") => {
                Some("Encoding".to_string())
            }
            (
                prim @ ("int" | "Int32" | "long" | "Int64" | "short" | "Int16" | "byte" | "Byte"
                | "sbyte" | "SByte" | "uint" | "UInt32" | "ulong" | "UInt64" | "ushort"
                | "UInt16" | "float" | "Single" | "double" | "Double" | "decimal" | "Decimal"
                | "char" | "Char"),
                "MinValue" | "MaxValue" | "Zero" | "One" | "NaN" | "Epsilon" | "PositiveInfinity"
                | "NegativeInfinity",
            ) => Some(normalize_primitive_name(prim).to_string()),
            // `ImmutableArray<T>.Empty` etc. preserves generic arguments from `receiver_type`.
            (
                "ImmutableArray" | "ImmutableList" | "ImmutableHashSet" | "ImmutableDictionary",
                "Empty",
            ) => Some(receiver_type.trim().to_string()),
            _ => None,
        }
    }

    fn resolve_static_receiver_name(&self, file: &SourceFile, raw_name: &str) -> Option<String> {
        let trimmed = raw_name.trim();
        if trimmed.is_empty() {
            return None;
        }
        // Check `using Alias = Target;`
        let (full, short) = simplify_type_name(trimmed);
        for u in file.usings.iter().chain(self.global_usings()) {
            if let UsingKind::Alias { alias } = &u.kind
                && alias == &short
                && !full.contains('.')
            {
                return Some(u.target.clone());
            }
        }
        if !self.resolve_type_symbols(file, trimmed).is_empty() {
            return Some(trimmed.to_string());
        }
        if self.find_loaded_dll_type(file, &full, &short).is_some() {
            return Some(trimmed.to_string());
        }
        if is_known_bcl_static_type(&short) {
            return Some(trimmed.to_string());
        }
        None
    }

    fn canonicalize_bcl_type_name(&self, file: &SourceFile, raw: &str) -> String {
        let trimmed = raw.trim().strip_prefix("global::").unwrap_or(raw.trim());
        let (full, short) = simplify_type_name(trimmed);
        for u in file.usings.iter().chain(self.global_usings()) {
            if let UsingKind::Alias { alias } = &u.kind
                && alias == &short
                && !full.contains('.')
            {
                return u.target.clone();
            }
        }
        if let Some(ty) = self.find_loaded_dll_type(file, &full, &short) {
            return ty.full_name;
        }
        trimmed.to_string()
    }

    fn find_loaded_dll_type(
        &self,
        file: &SourceFile,
        full: &str,
        short: &str,
    ) -> Option<TypeInfo> {
        if self.assemblies.is_empty() {
            return None;
        }
        if full.contains('.') {
            for asm in &self.assemblies {
                if let Some(ty) = asm.find_type(full) {
                    return Some(ty.clone());
                }
            }
        }
        let visible_ns = self.visible_namespaces_for_file(file);
        for ns in &visible_ns {
            for asm in &self.assemblies {
                if let Some(ty) = asm
                    .types
                    .iter()
                    .find(|t| t.namespace == *ns && t.name == short)
                {
                    return Some(ty.clone());
                }
            }
        }
        // Also check common implicit SDK namespaces when DLLs are loaded.
        for ns in IMPLICIT_BCL_NAMESPACES {
            for asm in &self.assemblies {
                if let Some(ty) = asm
                    .types
                    .iter()
                    .find(|t| t.namespace == *ns && t.name == short)
                {
                    return Some(ty.clone());
                }
            }
        }
        None
    }

    /// Resolves the type of a value identifier (local, parameter, field, property) at `at_offset`.
    pub(crate) fn resolve_value_identifier_type(
        &self,
        file: &SourceFile,
        name: &str,
        enclosing_type_qname: Option<&str>,
        local_env: &HashMap<String, String>,
        at_offset: usize,
    ) -> Option<String> {
        if let Some(ty) = local_env.get(name) {
            return Some(ty.clone());
        }

        if let Some(sym) = find_scoped_symbol(file, name, at_offset)
            && let Some(ty) = &sym.declared_type
            && ty != "var"
        {
            return Some(ty.clone());
        }

        // Check enclosing type and any outer enclosing types across all `partial` parts
        // (including primary constructor parameters declared on another part!).
        if let Some(enc) = enclosing_type_qname {
            for candidate_enc in enclosing_qname_ancestors(enc) {
                if let Some(sym) = self.find_member_on_qualified_type(candidate_enc, name, None)
                    && matches!(
                        sym.kind,
                        SymbolKind::Field
                            | SymbolKind::Property
                            | SymbolKind::Event
                            | SymbolKind::Parameter
                    )
                    && let Some(ty) = &sym.declared_type
                {
                    return Some(ty.clone());
                }
            }
        }

        // Check `using static` fields/properties (workspace `.cs` and known BCL / `.dll`).
        if let Some(sym) = self.find_static_using_member(file, name)
            && matches!(
                sym.kind,
                SymbolKind::Field | SymbolKind::Property | SymbolKind::EnumMember
            )
            && let Some(ty) = &sym.declared_type
        {
            return Some(ty.clone());
        }

        for u in file.usings.iter().chain(self.global_usings()) {
            if u.kind == UsingKind::Static
                && let Some(ty) = self.infer_bcl_static_member(file, &u.target, name)
            {
                return Some(ty);
            }
        }

        None
    }

    /// Resolves a type name string to candidate workspace type `Symbol`s in priority order.
    pub(crate) fn resolve_type_symbols(&self, file: &SourceFile, type_name: &str) -> Vec<&Symbol> {
        let (full, short) = simplify_type_name(type_name);
        if short.is_empty() {
            return Vec::new();
        }

        // Check if `type_name` is a `using Alias = Target;` in this file or global usings.
        for u in file.usings.iter().chain(self.global_usings()) {
            if let UsingKind::Alias { alias } = &u.kind
                && alias == &short
            {
                let (alias_full, alias_short) = simplify_type_name(&u.target);
                let aliased = self.resolve_type_symbols_raw(file, &alias_full, &alias_short);
                if !aliased.is_empty() {
                    return aliased;
                }
            }
        }

        self.resolve_type_symbols_raw(file, &full, &short)
    }

    fn resolve_type_symbols_raw(
        &self,
        file: &SourceFile,
        full: &str,
        short: &str,
    ) -> Vec<&Symbol> {
        let mut exact = Vec::new();
        let mut same_ns = Vec::new();
        let mut imported_ns = Vec::new();
        let mut fallback = Vec::new();

        let imported_namespaces = self.visible_namespaces_for_file(file);

        for f in self.files.values() {
            for sym in &f.symbols {
                if !sym.kind.is_type() {
                    continue;
                }
                if sym.qualified_name == full {
                    exact.push(sym);
                    continue;
                }
                if sym.name != short {
                    continue;
                }
                if file.namespaces.iter().any(|ns| ns == &sym.namespace)
                    || (file.namespaces.is_empty() && sym.namespace.is_empty())
                {
                    same_ns.push(sym);
                } else if imported_namespaces.iter().any(|ns| ns == &sym.namespace) {
                    imported_ns.push(sym);
                } else {
                    fallback.push(sym);
                }
            }
        }

        if !exact.is_empty() {
            exact
        } else if !same_ns.is_empty() {
            same_ns
        } else if !imported_ns.is_empty() {
            imported_ns
        } else {
            fallback
        }
    }

    /// Finds a member named `member_name` on a type resolved from `type_name`.
    pub(crate) fn find_member_on_type(
        &self,
        file: &SourceFile,
        type_name: &str,
        member_name: &str,
        preferred_kind: Option<SymbolKind>,
    ) -> Option<&Symbol> {
        let type_syms = self.resolve_type_symbols(file, type_name);
        for ty_sym in type_syms {
            if let Some(member) = self.find_member_on_qualified_type(
                &ty_sym.qualified_name,
                member_name,
                preferred_kind,
            ) {
                return Some(member);
            }
        }
        None
    }

    /// Finds a member declared inside `type_qname` across all files (supports `partial` classes/structs/records),
    /// preferring implementing definitions over bodyless `partial` method/property declaration stubs.
    pub(crate) fn find_member_on_qualified_type(
        &self,
        type_qname: &str,
        member_name: &str,
        preferred_kind: Option<SymbolKind>,
    ) -> Option<&Symbol> {
        let entries = self.members_by_type_qname.get(type_qname)?;
        let mut fallback_non_stub: Option<&Symbol> = None;
        let mut fallback_stub: Option<&Symbol> = None;
        let mut preferred_stub: Option<&Symbol> = None;

        for (uri, sym_idx) in entries {
            let Some(file) = self.files.get(uri) else {
                continue;
            };
            let Some(sym) = file.symbols.get(*sym_idx) else {
                continue;
            };
            if sym.name != member_name {
                continue;
            }
            let is_stub = file.partial_stubs.contains(&sym.selection_range);
            let matches_pref = preferred_kind.is_none_or(|k| sym.kind == k);
            if matches_pref {
                if !is_stub {
                    return Some(sym);
                }
                if preferred_stub.is_none() {
                    preferred_stub = Some(sym);
                }
            } else if !is_stub {
                if fallback_non_stub.is_none() {
                    fallback_non_stub = Some(sym);
                }
            } else if fallback_stub.is_none() {
                fallback_stub = Some(sym);
            }
        }

        preferred_stub.or(fallback_non_stub).or(fallback_stub)
    }

    pub(crate) fn find_static_using_member(
        &self,
        file: &SourceFile,
        member_name: &str,
    ) -> Option<&Symbol> {
        for u in file.usings.iter().chain(self.global_usings()) {
            if u.kind != UsingKind::Static {
                continue;
            }
            if let Some(sym) = self.find_member_on_type(file, &u.target, member_name, None)
                && sym.is_static
            {
                return Some(sym);
            }
        }
        None
    }

    fn find_extension_method_return_type(
        &self,
        file: &SourceFile,
        method_name: &str,
    ) -> Option<String> {
        let visible = self.visible_namespaces_for_file(file);
        for ns in &visible {
            for ext in self.extension_methods_in_namespace(ns) {
                if ext.method_name == method_name
                    && let Some(ret) = &ext.return_type
                {
                    return Some(ret.clone());
                }
            }
        }
        None
    }

    /// Returns all namespaces visible in `file`: its own namespaces, implicit enclosing parent namespaces
    /// (e.g. `A.B.C` -> `A.B`, `A`), file `using`s, and workspace `global using`s.
    pub(crate) fn visible_namespaces_for_file(&self, file: &SourceFile) -> Vec<String> {
        let mut out = Vec::new();
        for ns in &file.namespaces {
            if ns.is_empty() {
                continue;
            }
            let mut cur = ns.as_str();
            loop {
                if !out.iter().any(|existing| existing == cur) {
                    out.push(cur.to_string());
                }
                match cur.rfind('.') {
                    Some(dot) => cur = &cur[..dot],
                    None => break,
                }
            }
        }
        for u in file.usings.iter().chain(self.global_usings()) {
            if u.kind == UsingKind::Namespace && !out.contains(&u.target) {
                out.push(u.target.clone());
            }
        }
        out
    }
}

pub(crate) const IMPLICIT_BCL_NAMESPACES: &[&str] = &[
    "System",
    "System.Collections.Generic",
    "System.IO",
    "System.Linq",
    "System.Net.Http",
    "System.Threading",
    "System.Threading.Tasks",
];

// =============================================================================
// VarHintCollector: walks CST statements in order to support chained `var`s
// =============================================================================

struct VarHintCollector<'a> {
    index: &'a WorkspaceIndex,
    file: &'a SourceFile,
    hints: Vec<VarTypeHint>,
}

impl<'a> VarHintCollector<'a> {
    fn visit_node(
        &mut self,
        node: &SyntaxNode,
        current_ns: &str,
        enclosing_types: &[String],
        local_env: &mut HashMap<String, String>,
    ) {
        match node.kind() {
            SyntaxKind::FileScopedNamespaceDeclaration | SyntaxKind::NamespaceDeclaration => {
                let ns_part = extract_ns_part(node);
                let full_ns = join_qualified(current_ns, &ns_part);
                for child in node.child_nodes() {
                    self.visit_node(child, &full_ns, enclosing_types, local_env);
                }
                return;
            }
            SyntaxKind::ClassDeclaration
            | SyntaxKind::StructDeclaration
            | SyntaxKind::RecordDeclaration
            | SyntaxKind::InterfaceDeclaration => {
                let mut next_types = enclosing_types.to_vec();
                if let Some(name) = extract_type_name(node) {
                    next_types.push(name);
                }
                for child in node.child_nodes() {
                    let mut member_env = HashMap::new();
                    self.visit_node(child, current_ns, &next_types, &mut member_env);
                }
                return;
            }
            SyntaxKind::MethodDeclaration
            | SyntaxKind::ConstructorDeclaration
            | SyntaxKind::AccessorDeclaration => {
                let mut method_env = HashMap::new();
                for child in node.child_nodes() {
                    self.visit_node(child, current_ns, enclosing_types, &mut method_env);
                }
                return;
            }
            SyntaxKind::Block => {
                let mut block_env = local_env.clone();
                for child in node.child_nodes() {
                    self.visit_node(child, current_ns, enclosing_types, &mut block_env);
                }
                return;
            }
            SyntaxKind::LocalDeclarationStatement => {
                let enclosing_qname = build_enclosing_qname(current_ns, enclosing_types);
                self.inspect_var_elements(node.children(), enclosing_qname.as_deref(), local_env);
                return;
            }
            SyntaxKind::UsingStatement | SyntaxKind::ForStatement => {
                let enclosing_qname = build_enclosing_qname(current_ns, enclosing_types);
                let mut child_env = local_env.clone();
                self.inspect_inline_var_statement(
                    node,
                    enclosing_qname.as_deref(),
                    // For C# 8 `using var x = ...;` without parens, bind in the current block's `local_env`.
                    if node.kind() == SyntaxKind::UsingStatement
                        && !node
                            .child_tokens()
                            .any(|t| t.kind == SyntaxKind::OpenParen)
                    {
                        local_env
                    } else {
                        &mut child_env
                    },
                );
                for child in node.child_nodes() {
                    if child.kind().is_statement() {
                        self.visit_node(child, current_ns, enclosing_types, &mut child_env);
                    }
                }
                return;
            }
            SyntaxKind::ForEachStatement => {
                let enclosing_qname = build_enclosing_qname(current_ns, enclosing_types);
                let mut loop_env = local_env.clone();
                self.inspect_foreach_var(node, enclosing_qname.as_deref(), &mut loop_env);
                for child in node.child_nodes() {
                    if child.kind().is_statement() {
                        self.visit_node(child, current_ns, enclosing_types, &mut loop_env);
                    }
                }
                return;
            }
            _ => {}
        }

        for child in node.child_nodes() {
            self.visit_node(child, current_ns, enclosing_types, local_env);
        }
    }

    fn inspect_foreach_var(
        &mut self,
        node: &SyntaxNode,
        enclosing_qname: Option<&str>,
        loop_env: &mut HashMap<String, String>,
    ) {
        let children = node.children();
        let Some(open_idx) = children
            .iter()
            .position(|c| matches!(c, SyntaxElement::Token(t) if t.kind == SyntaxKind::OpenParen))
        else {
            return;
        };
        let Some(in_idx) = children[open_idx + 1..]
            .iter()
            .position(|c| matches!(c, SyntaxElement::Token(t) if t.is_keyword("in")))
            .map(|p| open_idx + 1 + p)
        else {
            return;
        };

        let header = &children[open_idx + 1..in_idx];
        let mut idx = 0;
        while idx < header.len() {
            if matches!(
                &header[idx],
                SyntaxElement::Token(t) if t.is_keyword("ref") || t.is_keyword("readonly")
            ) {
                idx += 1;
            } else {
                break;
            }
        }
        let Some(SyntaxElement::Token(var_tok)) = header.get(idx) else {
            return;
        };
        if !var_tok.is_keyword("var") {
            return;
        }
        let Some(SyntaxElement::Token(name_tok)) = header.get(idx + 1) else {
            return;
        };
        if !is_ident_like_token(name_tok) {
            return;
        }
        let Some(collection_elem) = children.get(in_idx + 1) else {
            return;
        };

        if let Some((coll_ty, _)) = self.index.infer_expression_type(
            self.file,
            collection_elem,
            enclosing_qname,
            loop_env,
            var_tok.range.start,
            0,
        ) && let Some(elem_ty) = extract_enumerable_element_type(&coll_ty)
        {
            let (line, column) = self.file.line_index.line_col_one_based(var_tok.range.start);
            loop_env.insert(name_tok.text.clone(), elem_ty.clone());
            self.hints.push(VarTypeHint {
                variable_name: name_tok.text.clone(),
                inferred_type: elem_ty,
                is_apparent: false,
                range: var_tok.range,
                line,
                column,
            });
        }
    }

    fn inspect_inline_var_statement(
        &mut self,
        node: &SyntaxNode,
        enclosing_qname: Option<&str>,
        local_env: &mut HashMap<String, String>,
    ) {
        let children = node.children();
        let has_paren = children
            .iter()
            .any(|c| matches!(c, SyntaxElement::Token(t) if t.kind == SyntaxKind::OpenParen));

        let slice = if has_paren {
            let start = children
                .iter()
                .position(
                    |c| matches!(c, SyntaxElement::Token(t) if t.kind == SyntaxKind::OpenParen),
                )
                .map_or(0, |p| p + 1);
            let end = children[start..]
                .iter()
                .position(|c| {
                    matches!(
                        c,
                        SyntaxElement::Token(t)
                            if t.kind == SyntaxKind::Semicolon || t.kind == SyntaxKind::CloseParen
                    )
                })
                .map_or(children.len(), |p| start + p);
            &children[start..end]
        } else {
            children
        };

        self.inspect_var_elements(slice, enclosing_qname, local_env);
    }

    fn inspect_var_elements(
        &mut self,
        elements: &[SyntaxElement],
        enclosing_qname: Option<&str>,
        local_env: &mut HashMap<String, String>,
    ) {
        let mut idx = 0;
        while idx < elements.len() {
            if matches!(
                &elements[idx],
                SyntaxElement::Token(t)
                    if t.kind.is_keyword()
                        && matches!(
                            t.text.as_str(),
                            "const" | "ref" | "readonly" | "scoped" | "await" | "using"
                        )
            ) {
                idx += 1;
            } else {
                break;
            }
        }

        let Some(SyntaxElement::Token(var_tok)) = elements.get(idx) else {
            return;
        };
        if !var_tok.is_keyword("var") {
            return;
        }
        let Some(SyntaxElement::Token(name_tok)) = elements.get(idx + 1) else {
            return;
        };
        if !is_ident_like_token(name_tok) {
            return;
        }
        let Some(SyntaxElement::Token(eq_tok)) = elements.get(idx + 2) else {
            return;
        };
        if eq_tok.text != "=" {
            return;
        }
        let Some(init_elem) = elements.get(idx + 3) else {
            return;
        };

        if let Some((inferred_type, is_apparent)) = self.index.infer_expression_type(
            self.file,
            init_elem,
            enclosing_qname,
            local_env,
            var_tok.range.start,
            0,
        ) {
            let (line, column) = self.file.line_index.line_col_one_based(var_tok.range.start);
            local_env.insert(name_tok.text.clone(), inferred_type.clone());
            self.hints.push(VarTypeHint {
                variable_name: name_tok.text.clone(),
                inferred_type,
                is_apparent,
                range: var_tok.range,
                line,
                column,
            });
        }
    }
}

// =============================================================================
// Binary operator promotion & BCL member inference helpers
// =============================================================================

fn infer_binary_operator_type(op: &str, lhs: Option<&str>, rhs: Option<&str>) -> Option<String> {
    let lhs_clean = lhs.map(|s| s.trim().trim_end_matches('?'));
    let rhs_clean = rhs.map(|s| s.trim().trim_end_matches('?'));

    if op == "+" && (lhs_clean == Some("string") || rhs_clean == Some("string")) {
        return Some("string".to_string());
    }

    if matches!(op, "<<" | ">>" | ">>>") {
        return lhs_clean.map(promote_shift_lhs);
    }

    if matches!(op, "&" | "|" | "^") && lhs_clean == Some("bool") && rhs_clean == Some("bool") {
        return Some("bool".to_string());
    }

    match (lhs_clean, rhs_clean) {
        (Some(l), Some(r)) => {
            if let Some(promoted) = promote_numeric_pair(l, r) {
                return Some(promoted.to_string());
            }
            if op == "-"
                && matches!(
                    (l, r),
                    ("DateTime", "DateTime") | ("DateTimeOffset", "DateTimeOffset")
                )
            {
                return Some("TimeSpan".to_string());
            }
            if matches!(op, "+" | "-")
                && matches!(
                    (l, r),
                    ("DateTime", "TimeSpan") | ("DateTimeOffset", "TimeSpan")
                )
            {
                return Some(l.to_string());
            }
            if l == r {
                return Some(l.to_string());
            }
            Some(l.to_string())
        }
        (Some(l), None) => {
            if is_small_integer(l) {
                Some("int".to_string())
            } else {
                Some(l.to_string())
            }
        }
        (None, Some(r)) => {
            if is_small_integer(r) {
                Some("int".to_string())
            } else {
                Some(r.to_string())
            }
        }
        (None, None) => None,
    }
}

fn promote_shift_lhs(ty: &str) -> String {
    let norm = normalize_primitive_name(ty);
    if is_small_integer(norm) {
        "int".to_string()
    } else {
        norm.to_string()
    }
}

fn is_small_integer(ty: &str) -> bool {
    matches!(
        normalize_primitive_name(ty),
        "byte" | "sbyte" | "short" | "ushort" | "char"
    )
}

fn is_numeric_primitive(ty: &str) -> bool {
    matches!(
        normalize_primitive_name(ty),
        "byte"
            | "sbyte"
            | "short"
            | "ushort"
            | "char"
            | "int"
            | "uint"
            | "long"
            | "ulong"
            | "float"
            | "double"
            | "decimal"
    )
}

fn promote_numeric_pair(lhs: &str, rhs: &str) -> Option<&'static str> {
    let l = normalize_primitive_name(lhs);
    let r = normalize_primitive_name(rhs);
    if !is_numeric_primitive(l) || !is_numeric_primitive(r) {
        return None;
    }
    if l == "decimal" || r == "decimal" {
        return Some("decimal");
    }
    if l == "double" || r == "double" {
        return Some("double");
    }
    if l == "float" || r == "float" {
        return Some("float");
    }
    if l == "ulong" || r == "ulong" {
        return Some("ulong");
    }
    if l == "long" || r == "long" {
        return Some("long");
    }
    if l == "uint" || r == "uint" {
        if matches!(l, "sbyte" | "short" | "int") || matches!(r, "sbyte" | "short" | "int") {
            return Some("long");
        }
        return Some("uint");
    }
    Some("int")
}

fn normalize_primitive_name(ty: &str) -> &str {
    match ty {
        "Int32" | "System.Int32" => "int",
        "Int64" | "System.Int64" => "long",
        "Int16" | "System.Int16" => "short",
        "Byte" | "System.Byte" => "byte",
        "SByte" | "System.SByte" => "sbyte",
        "UInt32" | "System.UInt32" => "uint",
        "UInt64" | "System.UInt64" => "ulong",
        "UInt16" | "System.UInt16" => "ushort",
        "Single" | "System.Single" => "float",
        "Double" | "System.Double" => "double",
        "Decimal" | "System.Decimal" => "decimal",
        "Boolean" | "System.Boolean" => "bool",
        "Char" | "System.Char" => "char",
        "String" | "System.String" => "string",
        other => other,
    }
}

fn is_known_bcl_static_type(short: &str) -> bool {
    matches!(
        short,
        "Task"
            | "ValueTask"
            | "Array"
            | "Enumerable"
            | "string"
            | "String"
            | "Guid"
            | "DateTime"
            | "DateTimeOffset"
            | "TimeSpan"
            | "CancellationToken"
            | "Math"
            | "MathF"
            | "Path"
            | "File"
            | "Directory"
            | "Environment"
            | "CultureInfo"
            | "StringComparer"
            | "Encoding"
            | "Convert"
            | "Enum"
            | "HashCode"
            | "Activator"
            | "JsonSerializer"
            | "Regex"
            | "ImmutableArray"
            | "ImmutableList"
            | "ImmutableHashSet"
            | "ImmutableDictionary"
            | "int"
            | "Int32"
            | "long"
            | "Int64"
            | "short"
            | "Int16"
            | "byte"
            | "Byte"
            | "sbyte"
            | "SByte"
            | "uint"
            | "UInt32"
            | "ulong"
            | "UInt64"
            | "ushort"
            | "UInt16"
            | "float"
            | "Single"
            | "double"
            | "Double"
            | "decimal"
            | "Decimal"
            | "bool"
            | "Boolean"
            | "char"
            | "Char"
    )
}

fn is_dll_enum(ty: &TypeInfo) -> bool {
    ty.is_value_type && ty.fields.iter().any(|f| !f.is_static && f.name == "value__")
}

fn infer_bcl_instance_or_linq_invocation(
    receiver_ty: Option<&str>,
    method_name: &str,
    type_args: &[String],
) -> Option<String> {
    // 1. `ConfigureAwait(false)` preserves the task's inner type so `await expr.ConfigureAwait(false)` unwraps `T`!
    if method_name == "ConfigureAwait"
        && let Some(recv) = receiver_ty
    {
        if let Some(inner) = unwrap_task_type(recv) {
            return Some(format!("ConfiguredTaskAwaitable<{inner}>"));
        }
        return Some(recv.to_string());
    }

    // 2. Universal `object` methods.
    match method_name {
        "ToString" => return Some("string".to_string()),
        "GetHashCode" => return Some("int".to_string()),
        "GetType" => return Some("Type".to_string()),
        "Equals" => return Some("bool".to_string()),
        "CompareTo" => return Some("int".to_string()),
        _ => {}
    }

    let recv = receiver_ty?.trim().trim_end_matches('?');
    let (_, recv_short) = simplify_type_name(recv);

    // 3. `string` / `ReadOnlySpan<char>` instance methods.
    if matches!(recv_short.as_str(), "string" | "String") {
        match method_name {
            "Trim"
            | "TrimStart"
            | "TrimEnd"
            | "ToUpper"
            | "ToUpperInvariant"
            | "ToLower"
            | "ToLowerInvariant"
            | "Substring"
            | "Replace"
            | "PadLeft"
            | "PadRight"
            | "Insert"
            | "Remove" => return Some("string".to_string()),
            "Split" => return Some("string[]".to_string()),
            "Contains" | "StartsWith" | "EndsWith" => return Some("bool".to_string()),
            "IndexOf" | "LastIndexOf" | "IndexOfAny" => return Some("int".to_string()),
            "AsSpan" => return Some("ReadOnlySpan<char>".to_string()),
            _ => {}
        }
    }

    if recv_short == "ReadOnlySpan" && matches!(method_name, "Trim" | "TrimStart" | "TrimEnd" | "Slice") {
        return Some(recv.to_string());
    }

    // 4. Collection & dictionary methods.
    if matches!(
        recv_short.as_str(),
        "List"
            | "HashSet"
            | "Dictionary"
            | "ConcurrentDictionary"
            | "IReadOnlyDictionary"
            | "IDictionary"
            | "ICollection"
            | "IList"
            | "ISet"
    ) && matches!(
        method_name,
        "Contains" | "ContainsKey" | "ContainsValue" | "Remove" | "TryGetValue" | "TryAdd" | "TryRemove"
    ) {
        return Some("bool".to_string());
    }

    // 5. `Encoding` instance methods.
    if recv_short == "Encoding" {
        match method_name {
            "GetBytes" => return Some("byte[]".to_string()),
            "GetString" => return Some("string".to_string()),
            "GetByteCount" => return Some("int".to_string()),
            _ => {}
        }
    }

    // 6. LINQ extension methods on enumerable/array/list receivers.
    if let Some(elem_ty) = extract_enumerable_element_type(recv) {
        match method_name {
            "ToList" => return Some(format!("List<{elem_ty}>")),
            "ToArray" => return Some(format!("{elem_ty}[]")),
            "ToHashSet" => return Some(format!("HashSet<{elem_ty}>")),
            "First" | "Single" | "Last" | "ElementAt" => return Some(elem_ty),
            "FirstOrDefault" | "SingleOrDefault" | "LastOrDefault" | "ElementAtOrDefault" => {
                return Some(format!("{elem_ty}?"));
            }
            "Where"
            | "OrderBy"
            | "OrderByDescending"
            | "ThenBy"
            | "ThenByDescending"
            | "Distinct"
            | "DistinctBy"
            | "Take"
            | "Skip"
            | "TakeWhile"
            | "SkipWhile"
            | "Reverse"
            | "Concat"
            | "Union"
            | "Intersect"
            | "Except"
            | "Append"
            | "Prepend" => return Some(format!("IEnumerable<{elem_ty}>")),
            "OfType" | "Cast" => {
                if let Some(t) = type_args.first() {
                    return Some(format!("IEnumerable<{t}>"));
                }
            }
            "Any" | "All" | "Contains" | "SequenceEqual" => return Some("bool".to_string()),
            "Count" => return Some("int".to_string()),
            "LongCount" => return Some("long".to_string()),
            _ => {}
        }
    }

    None
}

fn infer_bcl_instance_property(receiver_ty: &str, prop_name: &str) -> Option<String> {
    let recv = receiver_ty.trim().trim_end_matches('?');
    let (_, recv_short) = simplify_type_name(recv);

    match (recv_short.as_str(), prop_name) {
        ("string" | "String", "Length") => Some("int".to_string()),
        ("Span" | "ReadOnlySpan" | "Memory" | "ReadOnlyMemory", "Length") => {
            Some("int".to_string())
        }
        ("Span" | "ReadOnlySpan" | "Memory" | "ReadOnlyMemory", "IsEmpty") => {
            Some("bool".to_string())
        }
        (
            "List"
            | "IReadOnlyList"
            | "IList"
            | "ICollection"
            | "IReadOnlyCollection"
            | "HashSet"
            | "Dictionary"
            | "IReadOnlyDictionary"
            | "IDictionary"
            | "ConcurrentDictionary"
            | "Queue"
            | "Stack"
            | "ImmutableList"
            | "ImmutableHashSet"
            | "ImmutableDictionary",
            "Count",
        ) => Some("int".to_string()),
        ("ImmutableArray", "Length") => Some("int".to_string()),
        ("ImmutableArray", "IsEmpty" | "IsDefault" | "IsDefaultOrEmpty") => {
            Some("bool".to_string())
        }
        ("StringBuilder", "Length" | "Capacity") => Some("int".to_string()),
        ("CancellationToken", "IsCancellationRequested" | "CanBeCanceled") => {
            Some("bool".to_string())
        }
        ("Task" | "ValueTask", "IsCompleted" | "IsCompletedSuccessfully" | "IsFaulted" | "IsCanceled") => {
            Some("bool".to_string())
        }
        ("Task" | "ValueTask", "Result") => unwrap_task_type(recv),
        ("TimeSpan", "TotalMilliseconds" | "TotalSeconds" | "TotalMinutes" | "TotalHours" | "TotalDays") => {
            Some("double".to_string())
        }
        ("TimeSpan", "Ticks") => Some("long".to_string()),
        ("DateTime" | "DateTimeOffset", "Year" | "Month" | "Day" | "Hour" | "Minute" | "Second" | "Millisecond") => {
            Some("int".to_string())
        }
        ("Exception" | "InvalidOperationException" | "ArgumentException" | "ArgumentNullException" | "ArgumentOutOfRangeException", "Message") => {
            Some("string".to_string())
        }
        (_, "Length") if recv.ends_with(']') => Some("int".to_string()),
        (_, "LongLength") if recv.ends_with(']') => Some("long".to_string()),
        _ => None,
    }
}

fn extract_indexer_element_type(receiver_ty: &str) -> Option<String> {
    let recv = receiver_ty.trim().trim_end_matches('?');
    if recv == "string" || recv == "String" {
        return Some("char".to_string());
    }
    if let Some(elem) = strip_array_suffix(recv) {
        return Some(elem.to_string());
    }
    let (outer, args) = split_outer_generic_args(recv)?;
    let short = outer.rsplit('.').next().unwrap_or(outer);
    match short {
        "List" | "IReadOnlyList" | "IList" | "Span" | "ReadOnlySpan" | "Memory"
        | "ReadOnlyMemory" | "ImmutableArray" | "ImmutableList" | "ArraySegment" => {
            args.first().cloned()
        }
        "Dictionary" | "IReadOnlyDictionary" | "IDictionary" | "ConcurrentDictionary"
        | "ImmutableDictionary" | "SortedDictionary" => args.get(1).cloned(),
        _ => None,
    }
}

fn extract_enumerable_element_type(collection_ty: &str) -> Option<String> {
    let coll = collection_ty.trim().trim_end_matches('?');
    if coll == "string" || coll == "String" {
        return Some("char".to_string());
    }
    if let Some(elem) = strip_array_suffix(coll) {
        return Some(elem.to_string());
    }
    let (outer, args) = split_outer_generic_args(coll)?;
    let short = outer.rsplit('.').next().unwrap_or(outer);
    match short {
        "IEnumerable"
        | "IAsyncEnumerable"
        | "IReadOnlyList"
        | "IList"
        | "ICollection"
        | "IReadOnlyCollection"
        | "ISet"
        | "IReadOnlySet"
        | "List"
        | "HashSet"
        | "SortedSet"
        | "Queue"
        | "Stack"
        | "LinkedList"
        | "Span"
        | "ReadOnlySpan"
        | "Memory"
        | "ReadOnlyMemory"
        | "ImmutableArray"
        | "ImmutableList"
        | "ImmutableHashSet"
        | "IQueryable"
        | "IOrderedEnumerable"
        | "ArraySegment" => args.first().cloned(),
        "Dictionary" | "IReadOnlyDictionary" | "IDictionary" | "ConcurrentDictionary"
        | "ImmutableDictionary" | "SortedDictionary"
            if args.len() == 2 =>
        {
            Some(format!("KeyValuePair<{}, {}>", args[0], args[1]))
        }
        _ => None,
    }
}

fn strip_array_suffix(ty: &str) -> Option<&str> {
    let open = ty.rfind('[')?;
    if !ty.ends_with(']') {
        return None;
    }
    let inside = &ty[open + 1..ty.len() - 1];
    if inside.chars().all(|c| c == ',' || c.is_whitespace()) {
        Some(ty[..open].trim_end())
    } else {
        None
    }
}

fn split_outer_generic_args(ty: &str) -> Option<(&str, Vec<String>)> {
    let open = ty.find('<')?;
    let close = ty.rfind('>')?;
    if close <= open {
        return None;
    }
    let outer = ty[..open].trim();
    let inner = &ty[open + 1..close];
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    for ch in inner.chars() {
        match ch {
            '<' | '(' | '[' => {
                depth += 1;
                cur.push(ch);
            }
            '>' | ')' | ']' => {
                depth = depth.saturating_sub(1);
                cur.push(ch);
            }
            ',' if depth == 0 => {
                let t = cur.trim();
                if !t.is_empty() {
                    args.push(t.to_string());
                }
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    let t = cur.trim();
    if !t.is_empty() {
        args.push(t.to_string());
    }
    Some((outer, args))
}

fn is_this_token(elem: &SyntaxElement) -> bool {
    matches!(elem, SyntaxElement::Token(t) if t.is_keyword("this"))
}

fn enclosing_qname_ancestors(qname: &str) -> Vec<&str> {
    let mut out = vec![qname];
    let mut cur = qname;
    while let Some(dot) = cur.rfind('.') {
        cur = &cur[..dot];
        if !cur.is_empty() {
            out.push(cur);
        }
    }
    out
}

fn extract_invocation_arg_exprs(inv: &SyntaxNode) -> Vec<&SyntaxElement> {
    let Some(arg_list) = inv.first_child_by_kind(SyntaxKind::ArgumentList) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for arg in arg_list.children_by_kind(SyntaxKind::Argument) {
        let children = arg.children();
        let mut idx = 0;
        // Skip optional named label `name:`
        if children.len() >= 2
            && matches!(&children[0], SyntaxElement::Token(t) if is_ident_like_token(t))
            && matches!(&children[1], SyntaxElement::Token(t) if t.kind == SyntaxKind::Colon)
        {
            idx = 2;
        }
        // Skip `ref` / `out` / `in` modifiers
        while let Some(SyntaxElement::Token(t)) = children.get(idx) {
            if t.is_keyword("ref") || t.is_keyword("out") || t.is_keyword("in") {
                idx += 1;
            } else {
                break;
            }
        }
        if let Some(expr) = children.get(idx) {
            out.push(expr);
        }
    }
    out
}

// =============================================================================
// Helpers
// =============================================================================

pub(crate) fn infer_numeric_literal_type(raw: &str) -> &'static str {
    let cleaned: String = raw.chars().filter(|&c| c != '_').collect();
    let lower = cleaned.to_ascii_lowercase();

    if lower.starts_with("0x") || lower.starts_with("0b") {
        if lower.ends_with("ul") || lower.ends_with("lu") {
            return "ulong";
        }
        if lower.ends_with('u') {
            return "uint";
        }
        if lower.ends_with('l') {
            return "long";
        }
        return "int";
    }

    if lower.ends_with('m') {
        "decimal"
    } else if lower.ends_with('f') {
        "float"
    } else if lower.ends_with('d') {
        "double"
    } else if lower.ends_with("ul") || lower.ends_with("lu") {
        "ulong"
    } else if lower.ends_with('u') {
        "uint"
    } else if lower.ends_with('l') {
        "long"
    } else if lower.contains('.') || lower.contains('e') {
        "double"
    } else {
        "int"
    }
}

pub(crate) fn split_member_access(ma: &SyntaxNode) -> Option<(&SyntaxElement, &str)> {
    let children = ma.children();
    let dot_idx = children.iter().position(|c| {
        matches!(
            c,
            SyntaxElement::Token(t)
                if t.kind == SyntaxKind::Dot || t.text == "?." || t.text == "->"
        )
    })?;
    let receiver = children.get(dot_idx.checked_sub(1)?)?;
    let rhs = children.get(dot_idx + 1)?;
    let member_name = direct_callable_name(rhs)?;
    Some((receiver, member_name))
}

fn split_member_access_with_type_args(
    ma: &SyntaxNode,
) -> Option<(&SyntaxElement, &str, Vec<String>)> {
    let children = ma.children();
    let dot_idx = children.iter().position(|c| {
        matches!(
            c,
            SyntaxElement::Token(t)
                if t.kind == SyntaxKind::Dot || t.text == "?." || t.text == "->"
        )
    })?;
    let receiver = children.get(dot_idx.checked_sub(1)?)?;
    let rhs = children.get(dot_idx + 1)?;
    let (member_name, type_args) = direct_callable_name_and_type_args(rhs)?;
    Some((receiver, member_name, type_args))
}

pub(crate) fn direct_callable_name(elem: &SyntaxElement) -> Option<&str> {
    match elem {
        SyntaxElement::Token(tok) if is_ident_like_token(tok) => {
            Some(strip_verbatim_prefix(&tok.text))
        }
        SyntaxElement::Node(node) if node.kind() == SyntaxKind::GenericName => node
            .child_tokens()
            .find(|t| is_ident_like_token(t))
            .map(|t| strip_verbatim_prefix(&t.text)),
        _ => None,
    }
}

fn direct_callable_name_and_type_args(elem: &SyntaxElement) -> Option<(&str, Vec<String>)> {
    match elem {
        SyntaxElement::Token(tok) if is_ident_like_token(tok) => {
            Some((strip_verbatim_prefix(&tok.text), Vec::new()))
        }
        SyntaxElement::Node(node) if node.kind() == SyntaxKind::GenericName => {
            let name = node
                .child_tokens()
                .find(|t| is_ident_like_token(t))
                .map(|t| strip_verbatim_prefix(&t.text))?;
            let type_args = node
                .first_child_by_kind(SyntaxKind::TypeArgumentList)
                .map(extract_type_argument_strings)
                .unwrap_or_default();
            Some((name, type_args))
        }
        _ => None,
    }
}

fn extract_type_argument_strings(type_arg_list: &SyntaxNode) -> Vec<String> {
    let mut out = Vec::new();
    for child in type_arg_list.children() {
        match child {
            SyntaxElement::Token(t)
                if matches!(t.text.as_str(), "<" | ">" | ",") => {}
            other => {
                let s = clean_name_or_type(other);
                if !s.is_empty() {
                    out.push(s);
                }
            }
        }
    }
    out
}

pub(crate) fn find_scoped_symbol<'a>(
    file: &'a SourceFile,
    name: &str,
    at_offset: usize,
) -> Option<&'a Symbol> {
    // Pick the innermost lexical scope containing `at_offset`.
    file.symbols
        .iter()
        .filter(|s| s.kind.is_local() && s.name == name)
        .filter(|s| {
            let in_scope = s
                .scope_range
                .is_some_and(|r| r.start <= at_offset && at_offset <= r.end);
            let declared_before =
                s.kind != SymbolKind::LocalVariable || s.selection_range.start <= at_offset;
            in_scope && declared_before
        })
        .min_by_key(|s| s.scope_range.map_or(usize::MAX, |r| r.len()))
}

fn unwrap_task_type(ty: &str) -> Option<String> {
    let trimmed = ty.trim();
    let open = trimmed.find('<')?;
    let close = trimmed.rfind('>')?;
    if close <= open {
        return None;
    }
    let outer = trimmed[..open].trim();
    let outer_short = outer.rsplit('.').next().unwrap_or(outer);
    if matches!(
        outer_short,
        "Task"
            | "ValueTask"
            | "ConfiguredTaskAwaitable"
            | "ConfiguredValueTaskAwaitable"
    ) {
        let inner = trimmed[open + 1..close].trim();
        if !inner.is_empty() {
            return Some(inner.to_string());
        }
    }
    None
}

fn short_name(qname: &str) -> &str {
    qname.rsplit('.').next().unwrap_or(qname)
}

fn build_enclosing_qname(ns: &str, types: &[String]) -> Option<String> {
    if types.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    if !ns.is_empty() {
        parts.push(ns);
    }
    for t in types {
        parts.push(t.as_str());
    }
    Some(parts.join("."))
}

fn extract_ns_part(node: &SyntaxNode) -> String {
    let mut after_kw = false;
    for child in node.children() {
        match child {
            SyntaxElement::Token(tok) if tok.is_keyword("namespace") => after_kw = true,
            SyntaxElement::Token(tok)
                if after_kw
                    && matches!(tok.kind, SyntaxKind::Semicolon | SyntaxKind::OpenBrace) =>
            {
                break;
            }
            elem if after_kw => return clean_name_or_type(elem),
            _ => {}
        }
    }
    String::new()
}

fn extract_type_name(node: &SyntaxNode) -> Option<String> {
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
