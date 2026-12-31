//! Roslyn's wrapping suppression: where the formatter does not insert a line break.
//!
//! Every Roslyn line operation (a `{` on its own line, one statement per line, ...) is skipped
//! when the gap between its two tokens lies strictly inside a *suppress operation* that was
//! on one line in the original text. The rules add those operations node by node
//! (`SuppressFormattingRule`, `QueryExpressionFormattingRule`, `WrappingFormattingRule`), and
//! `WrappingFormattingRule` then removes some of the operations *of the same node* when
//! `csharp_preserve_single_line_blocks` or `csharp_preserve_single_line_statements` is
//! `false`. An operation added for an enclosing node survives, which is why
//! `F(e => { });` keeps its lambda on one line but `F(delegate { });` does not.
//!
//! Operations are kept as token ranges `[first, last]` (inclusive); a gap is suppressed
//! when some kept range holds both of its tokens.

use csfmt_config::FormatOptions;
use csfmt_syntax::SyntaxKind;

use crate::cst::CstIndex;

#[derive(Clone, Copy)]
struct Operation {
    first: usize,
    last: usize,
    /// `NoWrapping` (from `AddSuppressAllOperationIfOnMultipleLine`): kept whatever the
    /// layout, unlike `NoWrappingIfOnSingleLine`.
    always: bool,
    /// `SuppressOption.IgnoreElasticWrapping` (lambdas and local functions): a code fix's
    /// cleanup keeps it even when a token at its edge has elastic trivia.
    ignore_elastic: bool,
}

/// A suppress operation of one node, as a code fix's cleanup sees it (token indices,
/// inclusive).
pub(crate) struct SuppressOperation {
    pub first: usize,
    pub last: usize,
    /// Kept whatever the layout (`NoWrapping`), not only when on one line.
    pub always: bool,
    /// `IgnoreElasticWrapping`.
    pub ignore_elastic: bool,
}

/// The wrapping suppress operations Roslyn's rules give `node_id` (after
/// `WrappingFormattingRule`'s removals), before the one-line test.
pub(crate) fn node_suppress_operations(
    cst: &CstIndex<'_>,
    options: &FormatOptions,
    node_id: usize,
) -> Vec<SuppressOperation> {
    let node = &cst.nodes[node_id];
    if node.in_preprocessor_token_tree || node.kind == SyntaxKind::Error {
        return Vec::new();
    }
    let mut ops = Vec::new();
    Generator { cst }.node_operations(node_id, options, &mut ops);
    push_global_statement_operation(cst, node_id, &mut ops);
    ops.into_iter()
        .map(|op| SuppressOperation {
            first: op.first,
            last: op.last,
            always: op.always,
            ignore_elastic: op.ignore_elastic,
        })
        .collect()
}

/// A top-level statement is wrapped in a `GlobalStatement`, a member declaration:
/// `SuppressFormattingRule` keeps a member on one line when it is written so, and
/// `WrappingFormattingRule` removes only the operations of statements and braces, so the
/// preserve options do not break it (`if (a) b();` stays one line).
fn push_global_statement_operation(cst: &CstIndex<'_>, node_id: usize, ops: &mut Vec<Operation>) {
    let node = &cst.nodes[node_id];
    if node.kind.is_statement() && cst.parent_kind(node_id) == Some(SyntaxKind::CompilationUnit) {
        ops.push(Operation {
            first: node.first_tok,
            last: node.last_tok.saturating_sub(1),
            always: false,
            ignore_elastic: false,
        });
    }
}

/// Which token gaps Roslyn will not break.
pub(crate) struct WrappingSuppression {
    /// `suppressed[i]`: the gap between tokens `i - 1` and `i`.
    suppressed: Vec<bool>,
}

impl WrappingSuppression {
    /// `property_patterns`: the `{`/`}` pairs of property patterns (`PatternBraces::pairs`),
    /// which csfmt keeps flat inside their holder.
    pub(crate) fn build(
        cst: &CstIndex<'_>,
        options: &FormatOptions,
        property_patterns: &[(usize, usize)],
    ) -> Self {
        let count = cst.tokens.len();
        // Difference array over gap indices.
        let mut delta = vec![0i32; count + 2];
        let generator = Generator { cst };
        let mut ops = Vec::new();
        // `AddBraceSuppressOperations` of a `PropertyPatternClause` starts at the token before
        // its `{` (`, { } v => x` in a switch expression stays on one line). It covers the
        // brace pair's own operation, and `WrappingFormattingRule` removes only operations
        // from `{` on, so it holds whatever the preserve options say.
        for &(open, close) in property_patterns {
            if open > 0
                && close < count
                && !cst.is_in_error_node(open)
                && !cst.has_line_break_between(open - 1, close)
            {
                delta[open] += 1;
                delta[close + 1] -= 1;
            }
        }
        for node_id in 0..cst.nodes.len() {
            let node = &cst.nodes[node_id];
            if node.in_preprocessor_token_tree || node.kind == SyntaxKind::Error {
                continue;
            }
            ops.clear();
            generator.node_operations(node_id, options, &mut ops);
            push_global_statement_operation(cst, node_id, &mut ops);
            for op in &ops {
                if op.first >= op.last || op.last >= count {
                    continue;
                }
                if !op.always && cst.has_line_break_between(op.first, op.last) {
                    continue;
                }
                delta[op.first + 1] += 1;
                delta[op.last + 1] -= 1;
            }
        }
        let mut suppressed = vec![false; count];
        let mut running = 0;
        for (i, slot) in suppressed.iter_mut().enumerate() {
            running += delta[i];
            *slot = running > 0;
        }
        Self { suppressed }
    }

    /// Whether Roslyn suppresses a line break between tokens `next_idx - 1` and `next_idx`.
    pub(crate) fn suppresses(&self, next_idx: usize) -> bool {
        self.suppressed.get(next_idx).copied().unwrap_or(false)
    }
}

struct Generator<'c, 'a> {
    cst: &'c CstIndex<'a>,
}

impl Generator<'_, '_> {
    fn kind(&self, node_id: usize) -> SyntaxKind {
        self.cst.nodes[node_id].kind
    }

    fn first(&self, node_id: usize) -> usize {
        self.cst.nodes[node_id].first_tok
    }

    /// Inclusive last token.
    fn last(&self, node_id: usize) -> usize {
        self.cst.nodes[node_id].last_tok.saturating_sub(1)
    }

    fn is_empty(&self, node_id: usize) -> bool {
        self.cst.nodes[node_id].last_tok <= self.cst.nodes[node_id].first_tok
    }

    fn token_kind(&self, tok: usize) -> SyntaxKind {
        self.cst.tokens[tok].token.kind
    }

    fn child_of_kind(&self, node_id: usize, kind: SyntaxKind) -> Option<usize> {
        self.cst
            .direct_child_nodes_iter(node_id)
            .find(|&c| self.kind(c) == kind && !self.is_empty(c))
    }

    fn is_lambda(&self, node_id: usize) -> bool {
        self.kind(node_id) == SyntaxKind::LambdaExpression
    }

    fn is_anonymous_method(&self, node_id: usize) -> bool {
        // `delegate { }`, also after modifiers (`async delegate { }`).
        self.is_lambda(node_id)
            && self
                .cst
                .direct_child_tokens_iter(node_id)
                .any(|t| self.cst.tokens[t].token.is_keyword("delegate"))
    }

    /// `IsLambdaBodyBlock`: the block of a lambda (not of an anonymous method).
    fn is_lambda_body_block(&self, node_id: usize) -> bool {
        self.kind(node_id) == SyntaxKind::Block
            && self.cst.nodes[node_id]
                .parent
                .is_some_and(|p| self.is_lambda(p) && !self.is_anonymous_method(p))
    }

    /// `SyntaxNodeExtensions.GetBraces`.
    fn braces(&self, node_id: usize) -> Option<(usize, usize)> {
        match self.kind(node_id) {
            SyntaxKind::NamespaceDeclaration
            | SyntaxKind::ClassDeclaration
            | SyntaxKind::StructDeclaration
            | SyntaxKind::UnionDeclaration
            | SyntaxKind::RecordDeclaration
            | SyntaxKind::InterfaceDeclaration
            | SyntaxKind::EnumDeclaration
            | SyntaxKind::AccessorList
            | SyntaxKind::Block
            | SyntaxKind::SwitchStatement
            | SyntaxKind::InitializerExpression
            | SyntaxKind::SwitchExpression => self.cst.brace_pair(node_id),
            // csfmt keeps an anonymous type's braces in an initializer child.
            SyntaxKind::AnonymousObjectCreationExpression => self.anonymous_initializer(node_id).and_then(|init| self.cst.brace_pair(init)),
            SyntaxKind::WithExpression => self
                .child_of_kind(node_id, SyntaxKind::InitializerExpression)
                .and_then(|init| self.cst.brace_pair(init)),
            // `new() { ... }` (ImplicitObjectCreationExpression).
            SyntaxKind::ObjectCreationExpression if self.is_implicit_object_creation(node_id) => self
                .child_of_kind(node_id, SyntaxKind::InitializerExpression)
                .and_then(|init| self.cst.brace_pair(init)),
            _ => None,
        }
    }

    /// The initializer child holding an anonymous type's braces (not a node in Roslyn).
    fn anonymous_initializer(&self, node_id: usize) -> Option<usize> {
        if self.kind(node_id) != SyntaxKind::AnonymousObjectCreationExpression {
            return None;
        }
        self.child_of_kind(node_id, SyntaxKind::InitializerExpression)
    }

    fn is_implicit_object_creation(&self, node_id: usize) -> bool {
        let first = self.first(node_id);
        first + 1 < self.cst.tokens.len()
            && self.cst.tokens[first].token.is_keyword("new")
            && self.token_kind(first + 1) == SyntaxKind::OpenParen
    }

    fn is_member(&self, kind: SyntaxKind) -> bool {
        matches!(
            kind,
            SyntaxKind::NamespaceDeclaration
                | SyntaxKind::FileScopedNamespaceDeclaration
                | SyntaxKind::ClassDeclaration
                | SyntaxKind::StructDeclaration
                | SyntaxKind::UnionDeclaration
                | SyntaxKind::RecordDeclaration
                | SyntaxKind::InterfaceDeclaration
                | SyntaxKind::EnumDeclaration
                | SyntaxKind::DelegateDeclaration
                | SyntaxKind::FieldDeclaration
                | SyntaxKind::PropertyDeclaration
                | SyntaxKind::MethodDeclaration
                | SyntaxKind::ConstructorDeclaration
                | SyntaxKind::DestructorDeclaration
                | SyntaxKind::IndexerDeclaration
                | SyntaxKind::EventDeclaration
                | SyntaxKind::OperatorDeclaration
                | SyntaxKind::ExtensionDeclaration
                | SyntaxKind::EnumMemberDeclaration
        )
    }

    /// First token of a member after its attribute lists.
    fn first_after_attributes(&self, node_id: usize) -> usize {
        let mut first = self.first(node_id);
        for child in self.cst.direct_child_nodes_iter(node_id) {
            if self.kind(child) != SyntaxKind::AttributeList || self.first(child) != first {
                break;
            }
            first = self.cst.nodes[child].last_tok;
        }
        first
    }

    /// `WrappingFormattingRule.GetBracePair`.
    fn wrapping_brace_pair(&self, node_id: usize) -> Option<(usize, usize)> {
        match self.kind(node_id) {
            SyntaxKind::MethodDeclaration
            | SyntaxKind::ConstructorDeclaration
            | SyntaxKind::DestructorDeclaration
            | SyntaxKind::OperatorDeclaration
            | SyntaxKind::AccessorDeclaration => self
                .child_of_kind(node_id, SyntaxKind::Block)
                .and_then(|block| self.cst.brace_pair(block)),
            SyntaxKind::PropertyDeclaration => self
                .child_of_kind(node_id, SyntaxKind::AccessorList)
                .and_then(|list| self.cst.brace_pair(list)),
            _ => self.braces(node_id),
        }
    }

    fn is_statement(&self, kind: SyntaxKind) -> bool {
        matches!(
            kind,
            SyntaxKind::Block
                | SyntaxKind::IfStatement
                | SyntaxKind::SwitchStatement
                | SyntaxKind::ForStatement
                | SyntaxKind::ForEachStatement
                | SyntaxKind::WhileStatement
                | SyntaxKind::DoStatement
                | SyntaxKind::TryStatement
                | SyntaxKind::UsingStatement
                | SyntaxKind::LockStatement
                | SyntaxKind::FixedStatement
                | SyntaxKind::CheckedStatement
                | SyntaxKind::UnsafeStatement
                | SyntaxKind::LocalDeclarationStatement
                | SyntaxKind::ExpressionStatement
                | SyntaxKind::ReturnStatement
                | SyntaxKind::ThrowStatement
                | SyntaxKind::YieldStatement
                | SyntaxKind::BreakStatement
                | SyntaxKind::ContinueStatement
                | SyntaxKind::GotoStatement
                | SyntaxKind::LabeledStatement
                | SyntaxKind::EmptyStatement
                | SyntaxKind::LocalFunctionStatement
        )
    }

    /// `GetEmbeddedStatement`.
    fn embedded_statement(&self, node_id: usize) -> Option<usize> {
        let after = match self.kind(node_id) {
            SyntaxKind::IfStatement
            | SyntaxKind::WhileStatement
            | SyntaxKind::ForStatement
            | SyntaxKind::ForEachStatement
            | SyntaxKind::UsingStatement
            | SyntaxKind::LockStatement
            | SyntaxKind::FixedStatement => {
                self.cst
                    .delim_pair(node_id, SyntaxKind::OpenParen, SyntaxKind::CloseParen)?
                    .1
            }
            SyntaxKind::DoStatement | SyntaxKind::ElseClause | SyntaxKind::LabeledStatement => {
                self.first(node_id)
            }
            _ => return None,
        };
        self.cst
            .direct_child_nodes_iter(node_id)
            .find(|&c| self.first(c) > after && !self.is_empty(c))
            .filter(|&c| self.is_statement(self.kind(c)))
    }

    /// `WrappingFormattingRule.GetSpecificNodeSuppressionTokenRange`.
    fn specific_range(&self, node_id: usize) -> Option<(usize, usize)> {
        if let Some(statement) = self.embedded_statement(node_id) {
            let first_of_statement = self.first(statement);
            let first = first_of_statement.checked_sub(1)?;
            return Some(if self.kind(statement) == SyntaxKind::Block {
                (first, self.last(statement))
            } else {
                (first, first_of_statement)
            });
        }
        match self.kind(node_id) {
            SyntaxKind::SwitchSection => Some((self.first(node_id), self.last(node_id))),
            _ if self.is_anonymous_method(node_id) => Some((self.first(node_id), self.last(node_id))),
            _ => None,
        }
    }

    /// `IsInitializerForArrayOrCollectionCreationExpression`.
    fn is_array_or_collection_initializer(&self, node_id: usize) -> bool {
        if self.kind(node_id) != SyntaxKind::InitializerExpression {
            return false;
        }
        match self.cst.parent_kind(node_id) {
            Some(SyntaxKind::ArrayCreationExpression) => true,
            Some(SyntaxKind::ObjectCreationExpression) => {
                crate::cst::is_collection_initializer(self.cst, node_id)
            }
            // An `EqualsValueClause` (`int[] a = { 1 };`) or a `SimpleAssignmentExpression`: a
            // member of an object initializer (`new() { Items = { x } }`), whatever its braces
            // hold.
            Some(
                SyntaxKind::LocalDeclarationStatement
                | SyntaxKind::FieldDeclaration
                | SyntaxKind::PropertyDeclaration
                | SyntaxKind::AssignmentExpression,
            ) => true,
            _ => false,
        }
    }

    /// The items of an initializer, as token ranges split at its commas.
    fn initializer_items(&self, init: usize) -> Vec<(usize, usize)> {
        let Some((open, close)) = self.cst.brace_pair(init) else {
            return Vec::new();
        };
        let mut items = Vec::new();
        let mut start = open + 1;
        for comma in self.cst.direct_child_tokens_of_kind(init, SyntaxKind::Comma) {
            if comma > start {
                items.push((start, comma - 1));
            }
            start = comma + 1;
        }
        if close > start {
            items.push((start, close - 1));
        }
        items
    }

    fn node_operations(&self, node_id: usize, options: &FormatOptions, ops: &mut Vec<Operation>) {
        let kind = self.kind(node_id);
        if self.is_empty(node_id)
            || (kind == SyntaxKind::InitializerExpression
                && self.cst.parent_kind(node_id) == Some(SyntaxKind::AnonymousObjectCreationExpression))
        {
            return;
        }
        let first = self.first(node_id);
        let last = self.last(node_id);
        let add = |ops: &mut Vec<Operation>, first: usize, last: usize| {
            ops.push(Operation { first, last, always: false, ignore_elastic: false });
        };

        // QueryExpressionFormattingRule (up to the query's last token, which can be a missing
        // token on the next line).
        if kind == SyntaxKind::QueryExpression
            && !self.cst.ends_with_missing_token_on_a_later_line(node_id)
        {
            add(ops, first, last);
        }

        // SuppressFormattingRule.AddInitializerSuppressOperations.
        if self.is_array_or_collection_initializer(node_id) {
            if let Some((open, close)) = self.cst.brace_pair(node_id)
                && open > 0
            {
                ops.push(Operation { first: open - 1, last: close, always: true, ignore_elastic: false });
            }
        } else if kind == SyntaxKind::CollectionExpression {
            if let Some((open, close)) =
                self.cst.delim_pair(node_id, SyntaxKind::OpenBracket, SyntaxKind::CloseBracket)
            {
                ops.push(Operation { first: open, last: close, always: true, ignore_elastic: false });
            }
        } else if matches!(
            kind,
            SyntaxKind::ObjectCreationExpression | SyntaxKind::ArrayCreationExpression
        ) {
            if let Some(init) = self.child_of_kind(node_id, SyntaxKind::InitializerExpression) {
                add(ops, first, last);
                for (a, b) in self.initializer_items(init) {
                    if a != b {
                        add(ops, a, b);
                    }
                }
            }
        } else if let Some(init) = self.anonymous_initializer(node_id) {
            add(ops, first, last);
            for (a, b) in self.initializer_items(init) {
                if a != b {
                    add(ops, a, b);
                }
            }
        }

        // AddBraceSuppressOperations (SuppressFormattingRule and WrappingFormattingRule).
        if let Some((open, close)) = self.braces(node_id) {
            let start = if self.is_member(kind) {
                self.first_after_attributes(node_id)
            } else if self.is_lambda_body_block(node_id) {
                self.first(self.cst.nodes[node_id].parent.unwrap_or(node_id))
            } else {
                first
            };
            add(ops, start, close);
            add(ops, open, close);
        }

        // AddStatementExceptBlockSuppressOperations.
        if self.is_statement(kind) && kind != SyntaxKind::Block {
            add(ops, first, last);
        }

        // SuppressFormattingRule.AddSpecificNodesSuppressOperations.
        self.specific_operations(node_id, ops);

        // WrappingFormattingRule.AddSpecificNodesSuppressOperations.
        if let Some((a, b)) = self.specific_range(node_id) {
            add(ops, a, b);
        }

        // WrappingFormattingRule removals, applied to this node's operations only.
        if !options.preserve_single_line_blocks
            && let Some((open, close)) = self.wrapping_brace_pair(node_id)
        {
            let start = if self.is_lambda_body_block(node_id) {
                self.first(self.cst.nodes[node_id].parent.unwrap_or(node_id))
            } else {
                first
            };
            remove_within(ops, start, close);
            remove_within(ops, open, close);
        }
        if !options.preserve_single_line_statements {
            if self.is_statement(kind) && kind != SyntaxKind::Block {
                remove_within(ops, first, last);
            }
            if let Some((a, b)) = self.specific_range(node_id) {
                remove_within(ops, a, b);
            }
            if kind == SyntaxKind::IfStatement
                && let Some(else_clause) = self.child_of_kind(node_id, SyntaxKind::ElseClause)
                && let Some(statement) = self.embedded_statement(else_clause)
            {
                remove_within(ops, self.first(else_clause), self.first(statement));
            }
        }
    }

    fn specific_operations(&self, node_id: usize, ops: &mut Vec<Operation>) {
        let kind = self.kind(node_id);
        let first = self.first(node_id);
        let last = self.last(node_id);
        let add = |ops: &mut Vec<Operation>, first: usize, last: usize| {
            ops.push(Operation { first, last, always: false, ignore_elastic: false });
        };
        match kind {
            SyntaxKind::IfStatement => {
                if let Some(statement) = self.embedded_statement(node_id) {
                    add(ops, first, self.last(statement));
                }
                if let Some(else_clause) = self.child_of_kind(node_id, SyntaxKind::ElseClause)
                    && let Some(statement) = self.embedded_statement(else_clause)
                {
                    add(ops, self.first(else_clause), self.last(statement));
                }
            }
            SyntaxKind::SwitchExpressionArm | SyntaxKind::SwitchExpression => add(ops, first, last),
            // `case <pattern>:` (a `CasePatternSwitchLabel`: one with a `when` clause, a
            // property or list pattern, a combinator, `var` or a relational operator).
            SyntaxKind::SwitchLabel => {
                let mut tokens = self.cst.direct_child_tokens_iter(node_id);
                if tokens.next().is_some_and(|t| self.cst.tokens[t].token.is_keyword("case"))
                    && tokens.any(|t| {
                        let token = self.cst.tokens[t].token;
                        matches!(token.kind, SyntaxKind::OpenBrace | SyntaxKind::OpenBracket)
                            || ["when", "and", "or", "not", "var"].iter().any(|k| token.text == *k)
                            || (token.kind == SyntaxKind::Operator
                                && ["<", ">", "<=", ">="].contains(&token.text.as_str()))
                    })
                {
                    add(ops, first, last);
                }
            }
            // `expression is <pattern>` (an `IsPatternExpression`, not `o is T`).
            SyntaxKind::BinaryExpression => {
                if let Some(is_tok) = self
                    .cst
                    .direct_child_tokens_iter(node_id)
                    .find(|&t| self.cst.tokens[t].token.is_keyword("is"))
                    && !crate::spacing::is_type_test(self.cst, is_tok)
                {
                    add(ops, first, last);
                }
            }
            SyntaxKind::ConstructorInitializer => {
                if let Some(ctor) = self.cst.nodes[node_id].parent
                    && let Some(body) = self.child_of_kind(ctor, SyntaxKind::Block)
                    && let Some((_, close)) = self.cst.brace_pair(body)
                {
                    add(ops, first, close);
                }
            }
            SyntaxKind::DoStatement => {
                if let Some(statement) = self.embedded_statement(node_id) {
                    add(ops, first, self.last(statement));
                }
            }
            _ if self.is_member(kind) => {
                let after_attributes = self.first_after_attributes(node_id);
                add(ops, after_attributes, last);
                for attribute in self.cst.direct_child_nodes_iter(node_id) {
                    if self.kind(attribute) == SyntaxKind::AttributeList {
                        add(ops, self.first(attribute), last);
                    }
                }
                if kind == SyntaxKind::PropertyDeclaration
                    && let Some(list) = self.child_of_kind(node_id, SyntaxKind::AccessorList)
                    && self.last(list) < last
                {
                    add(ops, after_attributes, self.last(list));
                }
            }
            SyntaxKind::AccessorDeclaration => {
                let keyword = self.cst.direct_child_tokens_iter(node_id).find(|&t| {
                    let token = self.cst.tokens[t].token;
                    ["get", "set", "init", "add", "remove"]
                        .iter()
                        .any(|k| token.text == *k)
                });
                if let Some(keyword) = keyword {
                    add(ops, keyword, last);
                }
            }
            SyntaxKind::SwitchSection => {
                let labels: Vec<usize> = self
                    .cst
                    .direct_child_nodes_iter(node_id)
                    .filter(|&c| self.kind(c) == SyntaxKind::SwitchLabel)
                    .collect();
                if labels.len() < 2 {
                    add(ops, first, last);
                } else {
                    for &label in &labels[..labels.len() - 1] {
                        add(ops, self.first(label), self.last(label));
                    }
                    add(ops, self.first(labels[labels.len() - 1]), last);
                }
            }
            SyntaxKind::LambdaExpression | SyntaxKind::LocalFunctionStatement => {
                ops.push(Operation { first, last, always: false, ignore_elastic: true });
            }
            SyntaxKind::Parameter => {
                if let Some(attribute) = self.child_of_kind(node_id, SyntaxKind::AttributeList) {
                    ops.push(Operation { first: self.first(attribute), last, always: true, ignore_elastic: false });
                }
            }
            SyntaxKind::TryStatement | SyntaxKind::CatchClause | SyntaxKind::FinallyClause => {
                if let Some(block) = self.child_of_kind(node_id, SyntaxKind::Block)
                    && let Some((_, close)) = self.cst.brace_pair(block)
                {
                    add(ops, first, close);
                }
            }
            _ => {}
        }
    }
}

/// `WrappingFormattingRule.RemoveSuppressOperation`: drops the operations inside
/// `[first, last]`.
fn remove_within(ops: &mut Vec<Operation>, first: usize, last: usize) {
    ops.retain(|op| !(op.first >= first && op.last <= last));
}

