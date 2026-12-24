use csfmt_syntax::{
    LineIndex, SyntaxElement, SyntaxKind, SyntaxNode, SyntaxToken, TextRange, parse,
};

use std::collections::HashSet;

use crate::suppressions::SuppressionMap;
use crate::{LintConfig, LintDiagnostic, LintFix, LintSeverity, RuleDescriptor};

/// Complete catalog of all built-in syntactic lint rules.
pub(crate) const ALL_RULES: &[RuleDescriptor] = &[
    RuleDescriptor {
        id: "CSL001",
        name: "no-async-void",
        default_severity: LintSeverity::Warning,
        summary: "Avoid `async void` methods outside of event handlers; return `Task` instead.",
        has_fix: false,
    },
    RuleDescriptor {
        id: "CSL002",
        name: "no-empty-catch",
        default_severity: LintSeverity::Warning,
        summary: "Avoid completely empty `catch` blocks without statements or explanatory comments.",
        has_fix: false,
    },
    RuleDescriptor {
        id: "CSL003",
        name: "no-blocking-async",
        default_severity: LintSeverity::Warning,
        summary: "Avoid blocking on async code via `.Result`, `.Wait()`, or `.GetAwaiter().GetResult()`.",
        has_fix: false,
    },
    RuleDescriptor {
        id: "CSL004",
        name: "no-throw-ex",
        default_severity: LintSeverity::Error,
        summary: "Use `throw;` instead of `throw ex;` inside a `catch` block to preserve the stack trace.",
        has_fix: true,
    },
    RuleDescriptor {
        id: "CSL005",
        name: "no-thread-sleep-in-async",
        default_severity: LintSeverity::Warning,
        summary: "Avoid `Thread.Sleep(...)` inside `async` methods or lambdas; use `await Task.Delay(...)`.",
        has_fix: false,
    },
    RuleDescriptor {
        id: "CSL006",
        name: "prefer-utc-now",
        default_severity: LintSeverity::Info,
        summary: "Prefer `DateTime.UtcNow` or `TimeProvider` over `DateTime.Now`.",
        has_fix: true,
    },
    RuleDescriptor {
        id: "CSL007",
        name: "no-gc-collect",
        default_severity: LintSeverity::Warning,
        summary: "Avoid manual calls to `GC.Collect()`.",
        has_fix: false,
    },
    RuleDescriptor {
        id: "CSL008",
        name: "no-empty-destructor",
        default_severity: LintSeverity::Warning,
        summary: "Avoid empty finalizers/destructors, which add unnecessary GC overhead.",
        has_fix: false,
    },
    RuleDescriptor {
        id: "CSL009",
        name: "no-duplicate-using",
        default_severity: LintSeverity::Warning,
        summary: "Remove duplicate `using` directives in the same scope.",
        has_fix: true,
    },
    RuleDescriptor {
        id: "CSL010",
        name: "no-goto",
        default_severity: LintSeverity::Info,
        summary: "Avoid `goto` statements outside of `switch` (`goto case` / `goto default` are allowed).",
        has_fix: false,
    },
    RuleDescriptor {
        id: "CSL011",
        name: "no-public-mutable-field",
        default_severity: LintSeverity::Warning,
        summary: "Avoid `public` fields that are neither `const` nor `readonly`.",
        has_fix: false,
    },
    RuleDescriptor {
        id: "CSL012",
        name: "no-empty-statement",
        default_severity: LintSeverity::Info,
        summary: "Avoid stray empty statements `;` inside blocks.",
        has_fix: false,
    },
    RuleDescriptor {
        id: "CSL013",
        name: "no-redundant-tostring-in-interpolation",
        default_severity: LintSeverity::Info,
        summary: "Avoid redundant `.ToString()` calls inside string interpolations.",
        has_fix: true,
    },
    RuleDescriptor {
        id: "CSL014",
        name: "no-using-httpclient",
        default_severity: LintSeverity::Warning,
        summary: "Avoid disposing `new HttpClient()` in a `using` statement/declaration (socket exhaustion risk).",
        has_fix: false,
    },
    RuleDescriptor {
        id: "CSL015",
        name: "no-self-assignment",
        default_severity: LintSeverity::Error,
        summary: "Avoid identical self-assignments like `x = x;`.",
        has_fix: false,
    },
];

pub(crate) fn find_rule(id_or_name: &str) -> Option<&'static RuleDescriptor> {
    ALL_RULES.iter().find(|r| {
        r.id.eq_ignore_ascii_case(id_or_name) || r.name.eq_ignore_ascii_case(id_or_name)
    })
}

const RULE_CSL001: usize = 0;
const RULE_CSL002: usize = 1;
const RULE_CSL003: usize = 2;
const RULE_CSL004: usize = 3;
const RULE_CSL005: usize = 4;
const RULE_CSL006: usize = 5;
const RULE_CSL007: usize = 6;
const RULE_CSL008: usize = 7;
const RULE_CSL009: usize = 8;
const RULE_CSL010: usize = 9;
const RULE_CSL011: usize = 10;
const RULE_CSL012: usize = 11;
const RULE_CSL013: usize = 12;
const RULE_CSL014: usize = 13;
const RULE_CSL015: usize = 14;

/// Runs all enabled rules over `root` and returns sorted, non-suppressed diagnostics.
pub(crate) fn run_rules(
    root: &SyntaxNode,
    source: &str,
    line_index: &LineIndex,
    config: &LintConfig,
    suppressions: &SuppressionMap,
) -> Vec<LintDiagnostic> {
    let mut enabled = [false; 15];
    for (idx, desc) in ALL_RULES.iter().enumerate() {
        enabled[idx] = config.is_descriptor_enabled(desc);
    }

    let mut runner = RuleRunner {
        source,
        line_index,
        suppressions,
        enabled,
        base_offset: 0,
        max_local_len: source.len(),
        hole_depth: 0,
        diagnostics: Vec::new(),
        task_names: if enabled[RULE_CSL003] {
            collect_task_names(root)
        } else {
            HashSet::new()
        },
    };

    let init_state = VisitState::default();
    let mut using_scope = UsingScope::default();
    runner.visit_node(root, init_state, &mut using_scope);

    runner
        .diagnostics
        .sort_by_key(|d| (d.range.start, d.range.end, d.rule_id));
    runner.diagnostics
}

#[derive(Clone, Copy, Default)]
struct VisitState<'a> {
    in_async: bool,
    current_catch_var: Option<&'a str>,
    in_nameof: bool,
    parent_kind: Option<SyntaxKind>,
    is_invocation_callee: bool,
    is_assignment_lhs: bool,
}

#[derive(Clone)]
struct SeenUsing {
    tokens: Vec<String>,
    branch_path: Vec<(usize, usize)>,
}

/// Tracks seen `using` directives and preprocessor conditional branch stacks (`#if`/`#else`/`#endif`)
/// so duplicate detection is scope- and branch-aware.
#[derive(Clone, Default)]
struct UsingScope {
    seen: Vec<SeenUsing>,
    /// Active `#if` stack: `(group_id, branch_index)`.
    pp_stack: Vec<(usize, usize)>,
    next_group_id: usize,
}

impl UsingScope {
    fn update_preprocessor_from_trivia<'a>(
        &mut self,
        trivia: impl Iterator<Item = &'a csfmt_syntax::SyntaxTrivia>,
    ) {
        for tr in trivia {
            if tr.kind != SyntaxKind::PreprocessorDirective {
                continue;
            }
            let without_comment = tr.text.split("//").next().unwrap_or(&tr.text);
            let Some(after_hash) = without_comment.trim().strip_prefix('#') else {
                continue;
            };
            let directive = after_hash.split_whitespace().next().unwrap_or("");
            if directive.eq_ignore_ascii_case("if") {
                let id = self.next_group_id;
                self.next_group_id += 1;
                self.pp_stack.push((id, 0));
            } else if directive.eq_ignore_ascii_case("elif")
                || directive.eq_ignore_ascii_case("else")
            {
                if let Some(top) = self.pp_stack.last_mut() {
                    top.1 += 1;
                }
            } else if directive.eq_ignore_ascii_case("endif") {
                self.pp_stack.pop();
            }
        }
    }

    /// Records `key` at the current preprocessor branch path.
    /// Returns `true` if `key` was already active in this branch (or an enclosing unconditional/parent branch).
    fn record_and_check_duplicate(&mut self, tokens: Vec<String>) -> bool {
        let is_dup = self.seen.iter().any(|entry| {
            entry.tokens == tokens && self.pp_stack.starts_with(entry.branch_path.as_slice())
        });
        if !is_dup {
            self.seen.push(SeenUsing {
                tokens,
                branch_path: self.pp_stack.clone(),
            });
        }
        is_dup
    }
}

struct RuleRunner<'a> {
    source: &'a str,
    line_index: &'a LineIndex,
    suppressions: &'a SuppressionMap,
    enabled: [bool; 15],
    base_offset: usize,
    max_local_len: usize,
    hole_depth: usize,
    diagnostics: Vec<LintDiagnostic>,
    /// Names declared in the file with a `Task`/`ValueTask` type or initialized from an
    /// obviously asynchronous call (used by CSL003 without semantic information).
    task_names: HashSet<String>,
}

impl<'a> RuleRunner<'a> {
    fn emit(
        &mut self,
        rule_idx: usize,
        message: impl Into<String>,
        range: TextRange,
        fix: Option<LintFix>,
    ) {
        if !self.enabled[rule_idx] || range.end > self.max_local_len {
            return;
        }
        let abs_range = TextRange::new(
            self.base_offset + range.start,
            self.base_offset + range.end,
        );
        let desc = &ALL_RULES[rule_idx];
        let (line, column) = self.line_index.line_col_one_based(abs_range.start);
        if self
            .suppressions
            .is_suppressed(desc.id, desc.name, abs_range.start, line)
        {
            return;
        }
        let shifted_fix = fix.and_then(|mut f| {
            if f.range.end > self.max_local_len {
                return None;
            }
            f.range = TextRange::new(
                self.base_offset + f.range.start,
                self.base_offset + f.range.end,
            );
            Some(f)
        });
        self.diagnostics.push(LintDiagnostic {
            rule_id: desc.id,
            severity: desc.default_severity,
            message: message.into(),
            range: abs_range,
            line,
            column,
            fix: shifted_fix,
        });
    }

    fn visit_node(
        &mut self,
        node: &SyntaxNode,
        state: VisitState<'_>,
        using_scope: &mut UsingScope,
    ) {
        let kind = node.kind();

        // Scope containers for CSL009 (duplicate `using` directives)
        if matches!(
            kind,
            SyntaxKind::CompilationUnit
                | SyntaxKind::FileScopedNamespaceDeclaration
                | SyntaxKind::NamespaceDeclaration
        ) {
            if kind == SyntaxKind::NamespaceDeclaration {
                let mut child_scope = using_scope.clone();
                self.visit_scope_children(node, state, &mut child_scope);
            } else {
                self.visit_scope_children(node, state, using_scope);
            }
            return;
        }

        // Check rules applicable to this node
        match kind {
            SyntaxKind::MethodDeclaration | SyntaxKind::LocalFunctionStatement
                if self.enabled[RULE_CSL001] =>
            {
                self.check_async_void(node);
            }
            SyntaxKind::CatchClause if self.enabled[RULE_CSL002] => {
                self.check_empty_catch(node);
            }
            SyntaxKind::DestructorDeclaration if self.enabled[RULE_CSL008] => {
                self.check_empty_destructor(node);
            }
            SyntaxKind::GotoStatement if self.enabled[RULE_CSL010] => {
                self.check_goto(node);
            }
            SyntaxKind::FieldDeclaration if self.enabled[RULE_CSL011] => {
                self.check_public_mutable_field(node, state.parent_kind);
            }
            SyntaxKind::EmptyStatement if self.enabled[RULE_CSL012] => {
                self.check_empty_statement(node, state.parent_kind);
            }
            SyntaxKind::UsingStatement if self.enabled[RULE_CSL014] => {
                self.check_using_httpclient(node);
            }
            SyntaxKind::AssignmentExpression if self.enabled[RULE_CSL015] => {
                self.check_self_assignment(node, state.parent_kind);
            }
            SyntaxKind::ThrowStatement if self.enabled[RULE_CSL004] => {
                self.check_throw_ex(node, state.current_catch_var);
            }
            SyntaxKind::MemberAccessExpression if !state.in_nameof => {
                if self.enabled[RULE_CSL003]
                    && !state.is_invocation_callee
                    && !state.is_assignment_lhs
                {
                    self.check_blocking_result(node);
                }
                if self.enabled[RULE_CSL006]
                    && !state.is_invocation_callee
                    && !state.is_assignment_lhs
                {
                    self.check_datetime_now(node);
                }
            }
            SyntaxKind::InvocationExpression if !state.in_nameof => {
                if self.enabled[RULE_CSL003] {
                    self.check_blocking_invocation(node);
                }
                if self.enabled[RULE_CSL005] && state.in_async {
                    self.check_thread_sleep(node);
                }
                if self.enabled[RULE_CSL007] {
                    self.check_gc_collect(node);
                }
            }
            _ => {}
        }

        // Compute child traversal state
        let mut child_state = VisitState {
            in_async: state.in_async,
            current_catch_var: state.current_catch_var,
            in_nameof: state.in_nameof || kind == SyntaxKind::NameOfExpression,
            parent_kind: Some(kind),
            is_invocation_callee: false,
            is_assignment_lhs: false,
        };

        match kind {
            SyntaxKind::MethodDeclaration
            | SyntaxKind::LocalFunctionStatement
            | SyntaxKind::LambdaExpression => {
                child_state.in_async = has_direct_keyword(node, "async");
                child_state.current_catch_var = None;
            }
            SyntaxKind::ConstructorDeclaration
            | SyntaxKind::DestructorDeclaration
            | SyntaxKind::PropertyDeclaration
            | SyntaxKind::AccessorDeclaration
            | SyntaxKind::OperatorDeclaration
            | SyntaxKind::IndexerDeclaration
            | SyntaxKind::EventDeclaration
            | SyntaxKind::ClassDeclaration
            | SyntaxKind::StructDeclaration
            | SyntaxKind::RecordDeclaration
            | SyntaxKind::InterfaceDeclaration => {
                child_state.in_async = false;
                child_state.current_catch_var = None;
            }
            SyntaxKind::FinallyClause => {
                // `throw;` is illegal inside `finally` blocks (CS0156).
                child_state.current_catch_var = None;
            }
            SyntaxKind::CatchClause => {
                let catch_var = extract_catch_variable_name(node);
                // Recurse into children: `when (...)` does NOT have `throw;` valid,
                // only the catch `Block` does.
                for child in node.children() {
                    match child {
                        SyntaxElement::Node(child_node) => {
                            let mut st = child_state;
                            if child_node.kind() == SyntaxKind::Block {
                                st.current_catch_var = catch_var;
                            } else {
                                st.current_catch_var = None;
                            }
                            self.visit_node(child_node, st, using_scope);
                        }
                        SyntaxElement::Token(tok) => {
                            self.visit_token(tok, child_state);
                        }
                    }
                }
                return;
            }
            _ => {}
        }

        // Recurse into children, marking direct invocation callee / assignment LHS
        for (idx, child) in node.children().iter().enumerate() {
            match child {
                SyntaxElement::Node(child_node) => {
                    let mut st = child_state;
                    if idx == 0 && kind == SyntaxKind::InvocationExpression {
                        st.is_invocation_callee = true;
                    }
                    if idx == 0 && kind == SyntaxKind::AssignmentExpression {
                        st.is_assignment_lhs = true;
                    }
                    self.visit_node(child_node, st, using_scope);
                }
                SyntaxElement::Token(tok) => {
                    self.visit_token(tok, child_state);
                }
            }
        }
    }

    fn visit_scope_children(
        &mut self,
        scope_node: &SyntaxNode,
        state: VisitState<'_>,
        using_scope: &mut UsingScope,
    ) {
        let child_state = VisitState {
            in_async: false,
            current_catch_var: None,
            in_nameof: state.in_nameof,
            parent_kind: Some(scope_node.kind()),
            is_invocation_callee: false,
            is_assignment_lhs: false,
        };

        for child in scope_node.children() {
            match child {
                SyntaxElement::Token(tok) => {
                    using_scope.update_preprocessor_from_trivia(tok.leading_trivia.iter());
                    self.visit_token(tok, child_state);
                    using_scope.update_preprocessor_from_trivia(tok.trailing_trivia.iter());
                }
                SyntaxElement::Node(child_node) => {
                    if child_node.kind() == SyntaxKind::UsingDirective {
                        // Update preprocessor state from leading trivia of the first token
                        if let Some(first_tok) = child_node.first_token() {
                            using_scope
                                .update_preprocessor_from_trivia(first_tok.leading_trivia.iter());
                        }
                        if self.enabled[RULE_CSL009] {
                            self.check_duplicate_using(child_node, using_scope);
                        }
                        // Update preprocessor state from any remaining tokens inside the directive
                        for (i, tok) in child_node.tokens().enumerate() {
                            if i > 0 {
                                using_scope
                                    .update_preprocessor_from_trivia(tok.leading_trivia.iter());
                            }
                            using_scope
                                .update_preprocessor_from_trivia(tok.trailing_trivia.iter());
                        }
                    } else if child_node.kind() == SyntaxKind::FileScopedNamespaceDeclaration {
                        // `FileScopedNamespaceDeclaration` shares `using_scope` directly, so
                        // its recursive `visit_scope_children` updates preprocessor state itself.
                        self.visit_node(child_node, child_state, using_scope);
                    } else {
                        // Update preprocessor state across sibling declarations (e.g. #if/#endif around namespaces/types)
                        if let Some(first_tok) = child_node.first_token() {
                            using_scope
                                .update_preprocessor_from_trivia(first_tok.leading_trivia.iter());
                        }
                        self.visit_node(child_node, child_state, using_scope);
                        for (i, tok) in child_node.tokens().enumerate() {
                            if i > 0 {
                                using_scope
                                    .update_preprocessor_from_trivia(tok.leading_trivia.iter());
                            }
                            using_scope
                                .update_preprocessor_from_trivia(tok.trailing_trivia.iter());
                        }
                    }
                }
            }
        }
    }

    fn visit_token(&mut self, tok: &SyntaxToken, state: VisitState<'_>) {
        if tok.kind == SyntaxKind::StringLiteral && self.hole_depth < 16 {
            self.check_interpolated_string_token(&tok.text, tok.range.start, state);
        }
    }

    // -------------------------------------------------------------------------
    // CSL001: no-async-void
    // -------------------------------------------------------------------------
    fn check_async_void(&mut self, node: &SyntaxNode) {
        let mut async_tok: Option<&SyntaxToken> = None;
        let mut void_tok: Option<&SyntaxToken> = None;

        for child in node.children() {
            if let SyntaxElement::Node(n) = child
                && n.kind() == SyntaxKind::ParameterList
            {
                break;
            }
            if let SyntaxElement::Token(tok) = child {
                if tok.is_keyword("async") {
                    async_tok = Some(tok);
                } else if tok.is_keyword("void") {
                    void_tok = Some(tok);
                }
            }
        }

        let (Some(async_t), Some(void_t)) = (async_tok, void_tok) else {
            return;
        };

        if is_event_handler_signature(node) {
            return;
        }

        let range = TextRange::new(
            async_t.range.start.min(void_t.range.start),
            async_t.range.end.max(void_t.range.end),
        );
        self.emit(
            RULE_CSL001,
            "Avoid `async void` methods; return `Task` so exceptions can be awaited and observed.",
            range,
            None,
        );
    }

    // -------------------------------------------------------------------------
    // CSL002: no-empty-catch
    // -------------------------------------------------------------------------
    fn check_empty_catch(&mut self, catch_node: &SyntaxNode) {
        let Some(block) = catch_node.first_child_by_kind(SyntaxKind::Block) else {
            return;
        };
        if block.child_nodes().next().is_some() {
            return;
        }
        // Allow catch blocks that contain an explanatory comment inside `{ ... }`.
        let open_brace = block
            .child_tokens()
            .find(|t| t.kind == SyntaxKind::OpenBrace);
        let close_brace = block
            .child_tokens()
            .find(|t| t.kind == SyntaxKind::CloseBrace);

        let has_inner_comment = open_brace
            .is_some_and(|t| has_comment_trivia(&t.trailing_trivia))
            || close_brace.is_some_and(|t| has_comment_trivia(&t.leading_trivia));

        if has_inner_comment {
            return;
        }

        self.emit(
            RULE_CSL002,
            "Empty `catch` block silently swallows exceptions; handle the error or add an explanatory comment.",
            catch_node.trimmed_range(),
            None,
        );
    }

    // -------------------------------------------------------------------------
    // CSL003: no-blocking-async
    // -------------------------------------------------------------------------
    fn check_blocking_result(&mut self, member_access: &SyntaxNode) {
        let Some((_, member_tok)) = split_member_access(member_access) else {
            return;
        };
        // Only receivers that are known to be tasks: `.Result` is a common property name.
        if member_tok.text == "Result"
            && split_member_access(member_access)
                .is_some_and(|(receiver, _)| looks_like_task(receiver, &self.task_names))
        {
            self.emit(
                RULE_CSL003,
                "Blocking on `.Result` can cause deadlocks; use `await` instead.",
                member_access.trimmed_range(),
                None,
            );
        }
    }

    fn check_blocking_invocation(&mut self, invocation: &SyntaxNode) {
        let Some(callee_node) = invocation.children().first().and_then(SyntaxElement::as_node)
        else {
            return;
        };
        if callee_node.kind() != SyntaxKind::MemberAccessExpression {
            return;
        }
        let Some((receiver, member_tok)) = split_member_access(callee_node) else {
            return;
        };

        if member_tok.text == "Wait" {
            // Only tasks: `Wait()` is also the normal API of `Monitor`, `SemaphoreSlim`,
            // `ManualResetEventSlim`, `Barrier`, `Process`, ...
            if is_type_receiver(receiver, "Monitor") || !looks_like_task(receiver, &self.task_names)
            {
                return;
            }
            self.emit(
                RULE_CSL003,
                "Blocking on `.Wait()` can cause deadlocks; use `await` instead.",
                invocation.trimmed_range(),
                None,
            );
        } else if member_tok.text == "GetResult" {
            // Check for `<expr>.GetAwaiter().GetResult()` with 0 arguments on both calls
            let has_no_args = invocation
                .first_child_by_kind(SyntaxKind::ArgumentList)
                .is_some_and(|args| args.children_by_kind(SyntaxKind::Argument).next().is_none());
            if !has_no_args {
                return;
            }
            if let SyntaxElement::Node(recv_inv) = receiver
                && recv_inv.kind() == SyntaxKind::InvocationExpression
                && let Some(inner_callee) =
                    recv_inv.children().first().and_then(SyntaxElement::as_node)
                && inner_callee.kind() == SyntaxKind::MemberAccessExpression
                && let Some((_, inner_member)) = split_member_access(inner_callee)
                && inner_member.text == "GetAwaiter"
                && recv_inv
                    .first_child_by_kind(SyntaxKind::ArgumentList)
                    .is_some_and(|args| args.children_by_kind(SyntaxKind::Argument).next().is_none())
            {
                self.emit(
                    RULE_CSL003,
                    "Blocking on `.GetAwaiter().GetResult()` can cause deadlocks; use `await` instead.",
                    invocation.trimmed_range(),
                    None,
                );
            }
        }
    }

    // -------------------------------------------------------------------------
    // CSL004: no-throw-ex
    // -------------------------------------------------------------------------
    fn check_throw_ex(&mut self, throw_stmt: &SyntaxNode, catch_var: Option<&str>) {
        let Some(expected_var) = catch_var else {
            return;
        };
        // `ThrowStatement` children: `[Token("throw"), expr, Token(";")]`
        let children = throw_stmt.children();
        if children.len() != 3 {
            return;
        }
        let SyntaxElement::Token(ident_tok) = &children[1] else {
            return;
        };
        if !matches!(
            ident_tok.kind,
            SyntaxKind::Identifier | SyntaxKind::ContextualKeyword
        ) {
            return;
        }
        if ident_tok.text != expected_var {
            return;
        }

        let trimmed = throw_stmt.trimmed_range();
        // Only attach auto-fix when no comments live inside `throw <ex>;`
        let has_inner_comments = !has_no_inner_comments(throw_stmt);
        let fix = if has_inner_comments {
            None
        } else {
            Some(LintFix {
                description: "Replace with `throw;` to preserve stack trace".to_string(),
                range: trimmed,
                replacement: "throw;".to_string(),
            })
        };

        self.emit(
            RULE_CSL004,
            format!(
                "Re-throwing `{expected_var}` with `throw {expected_var};` resets the stack trace; use `throw;` instead."
            ),
            trimmed,
            fix,
        );
    }

    // -------------------------------------------------------------------------
    // CSL005: no-thread-sleep-in-async
    // -------------------------------------------------------------------------
    fn check_thread_sleep(&mut self, invocation: &SyntaxNode) {
        let Some(callee_node) = invocation.children().first().and_then(SyntaxElement::as_node)
        else {
            return;
        };
        if callee_node.kind() != SyntaxKind::MemberAccessExpression {
            return;
        }
        let Some((receiver, member_tok)) = split_member_access(callee_node) else {
            return;
        };
        if member_tok.text == "Sleep" && is_type_receiver(receiver, "Thread") {
            self.emit(
                RULE_CSL005,
                "Avoid `Thread.Sleep` inside `async` code; use `await Task.Delay(...)` instead.",
                invocation.trimmed_range(),
                None,
            );
        }
    }

    // -------------------------------------------------------------------------
    // CSL006: prefer-utc-now
    // -------------------------------------------------------------------------
    fn check_datetime_now(&mut self, member_access: &SyntaxNode) {
        let Some((receiver, member_tok)) = split_member_access(member_access) else {
            return;
        };
        if member_tok.text == "Now" && is_type_receiver(receiver, "DateTime") {
            let fix = Some(LintFix {
                description: "Replace `DateTime.Now` with `DateTime.UtcNow`".to_string(),
                range: member_tok.range,
                replacement: "UtcNow".to_string(),
            });
            self.emit(
                RULE_CSL006,
                "Prefer `DateTime.UtcNow` (or `TimeProvider`) over `DateTime.Now`.",
                member_access.trimmed_range(),
                fix,
            );
        }
    }

    // -------------------------------------------------------------------------
    // CSL007: no-gc-collect
    // -------------------------------------------------------------------------
    fn check_gc_collect(&mut self, invocation: &SyntaxNode) {
        let Some(callee_node) = invocation.children().first().and_then(SyntaxElement::as_node)
        else {
            return;
        };
        if callee_node.kind() != SyntaxKind::MemberAccessExpression {
            return;
        }
        let Some((receiver, member_tok)) = split_member_access(callee_node) else {
            return;
        };
        if member_tok.text == "Collect" && is_type_receiver(receiver, "GC") {
            self.emit(
                RULE_CSL007,
                "Avoid calling `GC.Collect()` manually; let the runtime manage garbage collection.",
                invocation.trimmed_range(),
                None,
            );
        }
    }

    // -------------------------------------------------------------------------
    // CSL008: no-empty-destructor
    // -------------------------------------------------------------------------
    fn check_empty_destructor(&mut self, destructor: &SyntaxNode) {
        let Some(block) = destructor.first_child_by_kind(SyntaxKind::Block) else {
            return;
        };
        if block.child_nodes().next().is_some() {
            return;
        }
        self.emit(
            RULE_CSL008,
            "Empty destructor/finalizer adds unnecessary GC overhead; remove it.",
            destructor.trimmed_range(),
            None,
        );
    }

    // -------------------------------------------------------------------------
    // CSL009: no-duplicate-using
    // -------------------------------------------------------------------------
    fn check_duplicate_using(&mut self, using_node: &SyntaxNode, using_scope: &mut UsingScope) {
        let key: Vec<String> = using_node
            .non_trivia_tokens()
            .into_iter()
            .map(|(_, text)| text.to_string())
            .collect();
        if key.is_empty() {
            return;
        }
        if !using_scope.record_and_check_duplicate(key) {
            return;
        }

        let trimmed = using_node.trimmed_range();
        let fix_range = compute_line_removal_range(self.source, self.line_index, trimmed);
        let fix = Some(LintFix {
            description: "Remove duplicate `using` directive".to_string(),
            range: fix_range,
            replacement: String::new(),
        });

        self.emit(
            RULE_CSL009,
            format!("Duplicate `using` directive `{}`.", using_node.trimmed_text()),
            trimmed,
            fix,
        );
    }

    // -------------------------------------------------------------------------
    // CSL010: no-goto
    // -------------------------------------------------------------------------
    fn check_goto(&mut self, goto_node: &SyntaxNode) {
        // `goto case ...;` and `goto default;` are allowed inside `switch`.
        let mut tokens = goto_node.child_tokens();
        let _goto_kw = tokens.next();
        if let Some(target_tok) = tokens.next()
            && (target_tok.is_keyword("case") || target_tok.is_keyword("default"))
        {
            return;
        }

        self.emit(
            RULE_CSL010,
            "Avoid `goto` statements outside of `switch` (`goto case`/`goto default`).",
            goto_node.trimmed_range(),
            None,
        );
    }

    // -------------------------------------------------------------------------
    // CSL011: no-public-mutable-field
    // -------------------------------------------------------------------------
    fn check_public_mutable_field(
        &mut self,
        field_node: &SyntaxNode,
        parent_kind: Option<SyntaxKind>,
    ) {
        if !matches!(
            parent_kind,
            Some(
                SyntaxKind::ClassDeclaration
                    | SyntaxKind::StructDeclaration
                    | SyntaxKind::RecordDeclaration
            )
        ) {
            return;
        }

        let mut is_public = false;
        let mut is_const_or_readonly = false;
        for tok in field_node.child_tokens() {
            if tok.is_keyword("public") {
                is_public = true;
            } else if tok.is_keyword("const") || tok.is_keyword("readonly") {
                is_const_or_readonly = true;
            }
        }

        if is_public && !is_const_or_readonly {
            self.emit(
                RULE_CSL011,
                "Avoid `public` mutable fields; make the field `readonly`/`const` or expose it via a property.",
                field_node.trimmed_range(),
                None,
            );
        }
    }

    // -------------------------------------------------------------------------
    // CSL012: no-empty-statement
    // -------------------------------------------------------------------------
    fn check_empty_statement(
        &mut self,
        empty_stmt: &SyntaxNode,
        parent_kind: Option<SyntaxKind>,
    ) {
        // Allow intentional empty statements in loop bodies (`for (;;);`, `while (Next());`)
        // and label targets (`done: ;`), while flagging stray `;` inside blocks and switch sections.
        if !matches!(
            parent_kind,
            Some(
                SyntaxKind::Block
                    | SyntaxKind::SwitchSection
                    | SyntaxKind::IfStatement
                    | SyntaxKind::ElseClause
                    | SyntaxKind::CompilationUnit
            )
        ) {
            return;
        }

        self.emit(
            RULE_CSL012,
            "Remove stray empty statement `;`.",
            empty_stmt.trimmed_range(),
            None,
        );
    }

    // -------------------------------------------------------------------------
    // CSL013: no-redundant-tostring-in-interpolation (+ inner hole linting)
    // -------------------------------------------------------------------------
    fn check_interpolated_string_token(
        &mut self,
        literal: &str,
        token_local_start: usize,
        state: VisitState<'_>,
    ) {
        let holes = extract_interpolation_holes(literal);
        if holes.is_empty() {
            return;
        }

        let prev_base = self.base_offset;
        let prev_max = self.max_local_len;
        self.hole_depth += 1;

        for (rel_start, rel_end) in holes {
            let expr_src = &literal[rel_start..rel_end];
            if expr_src.trim().is_empty() {
                continue;
            }
            let snippet = format!("{expr_src};");
            let parsed = parse(&snippet);
            let root = parsed.syntax();

            self.base_offset = prev_base + token_local_start + rel_start;
            self.max_local_len = expr_src.len();

            // Check CSL013: top-level expression of the hole is `<expr>.ToString()` with 0 args.
            if self.enabled[RULE_CSL013]
                && let Some(expr_stmt) = root.first_child_by_kind(SyntaxKind::ExpressionStatement)
                && let Some(SyntaxElement::Node(inv)) = expr_stmt.children().first()
                && inv.kind() == SyntaxKind::InvocationExpression
                && let Some(SyntaxElement::Node(callee)) = inv.children().first()
                && callee.kind() == SyntaxKind::MemberAccessExpression
                && let Some((receiver, op_tok, member_tok)) = split_member_access_with_op(callee)
                && matches!(op_tok.text.as_str(), "." | "?.")
                && member_tok.text == "ToString"
                && !is_base_receiver(receiver)
                && let Some(arg_list) = inv.first_child_by_kind(SyntaxKind::ArgumentList)
                && arg_list.children_by_kind(SyntaxKind::Argument).next().is_none()
                && let Some(close_paren) = arg_list
                    .child_tokens()
                    .find(|t| t.kind == SyntaxKind::CloseParen)
            {
                let inv_range = inv.trimmed_range();
                if inv_range.end <= expr_src.len() && close_paren.range.end <= expr_src.len() {
                    let suffix_slice = &expr_src[op_tok.range.start..close_paren.range.end];
                    let has_comments =
                        suffix_slice.contains("//") || suffix_slice.contains("/*");
                    let fix = if has_comments {
                        None
                    } else {
                        Some(LintFix {
                            description: "Remove redundant `.ToString()` call".to_string(),
                            range: TextRange::new(op_tok.range.start, close_paren.range.end),
                            replacement: String::new(),
                        })
                    };
                    self.emit(
                        RULE_CSL013,
                        "Redundant `.ToString()` inside string interpolation; remove it.",
                        inv_range,
                        fix,
                    );
                }
            }

            // Visit the parsed expression inside the hole so rules like CSL003, CSL006,
            // and nested CSL013 also work seamlessly inside string interpolations.
            if let Some(expr_stmt) = root.first_child_by_kind(SyntaxKind::ExpressionStatement) {
                let mut inner_using_scope = UsingScope::default();
                let inner_state = VisitState {
                    in_async: state.in_async,
                    current_catch_var: None,
                    in_nameof: state.in_nameof,
                    parent_kind: Some(SyntaxKind::ExpressionStatement),
                    is_invocation_callee: false,
                    is_assignment_lhs: false,
                };
                for child in expr_stmt.children() {
                    match child {
                        SyntaxElement::Node(n) => {
                            self.visit_node(n, inner_state, &mut inner_using_scope);
                        }
                        SyntaxElement::Token(t) => {
                            self.visit_token(t, inner_state);
                        }
                    }
                }
            }
        }

        self.hole_depth -= 1;
        self.base_offset = prev_base;
        self.max_local_len = prev_max;
    }

    // -------------------------------------------------------------------------
    // CSL014: no-using-httpclient
    // -------------------------------------------------------------------------
    fn check_using_httpclient(&mut self, using_stmt: &SyntaxNode) {
        // Inspect ONLY the header elements (before `)` in `using (...) stmt`, or before `;` in `using var ...;`),
        // never the body block of `using (...) { ... }`.
        let children = using_stmt.children();
        let header_end = children
            .iter()
            .position(|el| {
                matches!(
                    el,
                    SyntaxElement::Token(t)
                        if matches!(t.kind, SyntaxKind::CloseParen | SyntaxKind::Semicolon)
                )
            })
            .unwrap_or(children.len());
        let header = &children[..header_end];

        // Determine if the declared variable type in the header is `HttpClient` (for target-typed `new()`).
        let declared_type_is_httpclient = header_declares_httpclient(header);

        let mut found_httpclient_new = false;
        for el in header {
            if let SyntaxElement::Node(node) = el {
                for desc in node.descendants() {
                    if desc.kind() == SyntaxKind::ObjectCreationExpression
                        && is_httpclient_object_creation(desc, declared_type_is_httpclient)
                    {
                        found_httpclient_new = true;
                        break;
                    }
                }
                if found_httpclient_new {
                    break;
                }
            }
        }

        if !found_httpclient_new {
            return;
        }

        // Report on the header span (`using (...)` or `using var ...;`).
        let range = if let Some(first) = using_stmt.first_token() {
            let end_offset = children
                .get(header_end)
                .and_then(SyntaxElement::as_token)
                .map_or_else(|| using_stmt.trimmed_range().end, |t| t.range.end);
            TextRange::new(first.range.start, end_offset)
        } else {
            using_stmt.trimmed_range()
        };

        self.emit(
            RULE_CSL014,
            "Avoid wrapping `new HttpClient()` in a `using` statement; reuse a shared instance or use `IHttpClientFactory` to prevent socket exhaustion.",
            range,
            None,
        );
    }

    // -------------------------------------------------------------------------
    // CSL015: no-self-assignment
    // -------------------------------------------------------------------------
    fn check_self_assignment(
        &mut self,
        assign: &SyntaxNode,
        parent_kind: Option<SyntaxKind>,
    ) {
        // Exclude object/collection initializers like `new Foo { Name = Name }` where
        // the LHS is the target member and the RHS is an enclosing variable/property.
        if parent_kind == Some(SyntaxKind::InitializerExpression) {
            return;
        }

        let children = assign.children();
        if children.len() != 3 {
            return;
        }
        let SyntaxElement::Token(op_tok) = &children[1] else {
            return;
        };
        if op_tok.text != "=" {
            return;
        }

        let lhs = &children[0];
        let rhs = &children[2];

        if !is_side_effect_free(lhs) {
            return;
        }

        let lhs_tokens = element_non_trivia_tokens(lhs);
        if lhs_tokens.is_empty() {
            return;
        }
        let rhs_tokens = element_non_trivia_tokens(rhs);
        if lhs_tokens == rhs_tokens {
            self.emit(
                RULE_CSL015,
                format!("Self-assignment `{}` has no effect.", assign.trimmed_text()),
                assign.trimmed_range(),
                None,
            );
        }
    }
}

// =============================================================================
// Shared CST & Text Helpers
// =============================================================================

fn has_direct_keyword(node: &SyntaxNode, kw: &str) -> bool {
    node.child_tokens().any(|t| t.is_keyword(kw))
}

fn has_comment_trivia(trivia: &[csfmt_syntax::SyntaxTrivia]) -> bool {
    trivia.iter().any(|t| {
        matches!(
            t.kind,
            SyntaxKind::SingleLineComment
                | SyntaxKind::MultiLineComment
                | SyntaxKind::XmlDocComment
        )
    })
}

fn has_no_inner_comments(node: &SyntaxNode) -> bool {
    let tokens: Vec<&SyntaxToken> = node
        .tokens()
        .filter(|t| t.kind != SyntaxKind::Eof)
        .collect();
    for (i, tok) in tokens.iter().enumerate() {
        if i > 0 && has_comment_trivia(&tok.leading_trivia) {
            return false;
        }
        if i + 1 < tokens.len() && has_comment_trivia(&tok.trailing_trivia) {
            return false;
        }
    }
    true
}

/// Detects standard .NET event handler signature: `(object[?] sender, *EventArgs[?] e)`.
fn is_event_handler_signature(node: &SyntaxNode) -> bool {
    let Some(param_list) = node.first_child_by_kind(SyntaxKind::ParameterList) else {
        return false;
    };
    let params: Vec<&SyntaxNode> = param_list
        .children_by_kind(SyntaxKind::Parameter)
        .collect();
    if params.len() != 2 {
        return false;
    }
    let first_is_object = parameter_type_base_name(params[0])
        .is_some_and(|name| name == "object" || name == "Object");
    let second_is_event_args =
        parameter_type_base_name(params[1]).is_some_and(|name| name.ends_with("EventArgs"));
    first_is_object && second_is_event_args
}

/// Extracts the rightmost base type identifier of a `Parameter` (ignoring `?`, generics, and namespaces).
fn parameter_type_base_name(param: &SyntaxNode) -> Option<&str> {
    // Skip leading attributes and parameter modifiers (`this`, `params`, `ref`, `out`, `in`, `scoped`, `readonly`).
    for child in param.children() {
        match child {
            SyntaxElement::Node(n) if n.kind() == SyntaxKind::AttributeList => continue,
            SyntaxElement::Token(t)
                if t.kind.is_keyword()
                    && matches!(
                        t.text.as_str(),
                        "this" | "params" | "ref" | "out" | "in" | "scoped" | "readonly"
                    ) =>
            {
                continue;
            }
            other => return type_element_base_name(other),
        }
    }
    None
}

/// Returns the rightmost simple type name of a type `SyntaxElement` (stripping `?`, `[]`, `<T>`, and namespace qualifiers).
fn type_element_base_name(el: &SyntaxElement) -> Option<&str> {
    match el {
        SyntaxElement::Token(tok) => Some(tok.text.as_str()),
        SyntaxElement::Node(node) => match node.kind() {
            SyntaxKind::NullableType | SyntaxKind::ArrayType | SyntaxKind::GenericName => {
                node.children().first().and_then(type_element_base_name)
            }
            SyntaxKind::QualifiedName => node.children().last().and_then(type_element_base_name),
            _ => None,
        },
    }
}

/// Extracts the caught variable name from `catch (Exception ex)` if present.
fn extract_catch_variable_name(catch_node: &SyntaxNode) -> Option<&str> {
    let children = catch_node.children();
    let open_idx = children
        .iter()
        .position(|c| matches!(c, SyntaxElement::Token(t) if t.kind == SyntaxKind::OpenParen))?;
    let close_idx = children[open_idx + 1..]
        .iter()
        .position(|c| matches!(c, SyntaxElement::Token(t) if t.kind == SyntaxKind::CloseParen))
        .map(|rel| open_idx + 1 + rel)?;

    // Between `(` and `)` we have either `[ty]` or `[ty, Token(var_name)]`.
    let inside = &children[open_idx + 1..close_idx];
    if inside.len() >= 2
        && let SyntaxElement::Token(tok) = &inside[inside.len() - 1]
        && matches!(
            tok.kind,
            SyntaxKind::Identifier | SyntaxKind::ContextualKeyword
        )
    {
        return Some(tok.text.as_str());
    }
    None
}

fn split_member_access(node: &SyntaxNode) -> Option<(&SyntaxElement, &SyntaxToken)> {
    split_member_access_with_op(node).map(|(recv, _, mem)| (recv, mem))
}

fn split_member_access_with_op(
    node: &SyntaxNode,
) -> Option<(&SyntaxElement, &SyntaxToken, &SyntaxToken)> {
    let children = node.children();
    if children.len() != 3 {
        return None;
    }
    let receiver = &children[0];
    let SyntaxElement::Token(op_tok) = &children[1] else {
        return None;
    };
    let member_tok = match &children[2] {
        SyntaxElement::Token(tok) => tok,
        SyntaxElement::Node(n) if n.kind() == SyntaxKind::GenericName => {
            n.children().first().and_then(SyntaxElement::as_token)?
        }
        _ => return None,
    };
    Some((receiver, op_tok, member_tok))
}

/// Names declared (fields, properties, parameters, locals) with a `Task`/`ValueTask` type,
/// or as `var` initialized from a call that obviously returns a task.
fn collect_task_names(root: &SyntaxNode) -> HashSet<String> {
    let mut names = HashSet::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if matches!(
            node.kind(),
            SyntaxKind::FieldDeclaration
                | SyntaxKind::PropertyDeclaration
                | SyntaxKind::Parameter
                | SyntaxKind::LocalDeclarationStatement
        ) {
            collect_declared_task_names(node, &mut names);
        }
        for child in node.children() {
            if let SyntaxElement::Node(n) = child {
                stack.push(n);
            }
        }
    }
    names
}

fn collect_declared_task_names(decl: &SyntaxNode, names: &mut HashSet<String>) {
    let children = decl.children();
    // The type is the first element that is not an attribute or a modifier keyword.
    let Some(type_idx) = children.iter().position(|c| match c {
        SyntaxElement::Node(n) => n.kind() != SyntaxKind::AttributeList,
        SyntaxElement::Token(t) => {
            let modifier = (t.kind == SyntaxKind::Keyword && is_modifier_keyword(&t.text))
                || matches!(t.text.as_str(), "async" | "required" | "scoped");
            !modifier
        }
    }) else {
        return;
    };
    let is_var = matches!(&children[type_idx], SyntaxElement::Token(t) if t.text == "var");
    let type_is_task = is_task_type(&children[type_idx]);
    let mut expect_name = true;
    let mut i = type_idx + 1;
    while i < children.len() {
        match &children[i] {
            SyntaxElement::Token(t) if expect_name && t.kind == SyntaxKind::Identifier => {
                let initializer = match children.get(i + 1) {
                    Some(SyntaxElement::Token(op)) if op.text == "=" => children.get(i + 2),
                    _ => None,
                };
                let task_like = type_is_task
                    || (is_var && initializer.is_some_and(is_obviously_async_call));
                if task_like {
                    names.insert(t.text.to_string());
                }
                expect_name = false;
            }
            SyntaxElement::Token(t) if t.kind == SyntaxKind::Comma => expect_name = true,
            _ => {}
        }
        i += 1;
    }
}

fn is_modifier_keyword(text: &str) -> bool {
    matches!(
        text,
        "public" | "private" | "protected" | "internal" | "static" | "readonly" | "const"
            | "volatile" | "new" | "unsafe" | "virtual" | "override" | "abstract" | "sealed"
            | "extern" | "fixed" | "ref" | "out" | "in" | "params" | "this"
    )
}

/// Whether a type syntax names `Task`, `ValueTask` or a generic version of them.
fn is_task_type(element: &SyntaxElement) -> bool {
    let last = match element {
        SyntaxElement::Token(t) => Some(t.text.as_str()),
        SyntaxElement::Node(n) => match n.kind() {
            SyntaxKind::GenericName => n
                .children()
                .first()
                .and_then(SyntaxElement::as_token)
                .map(|t| t.text.as_str()),
            SyntaxKind::QualifiedName => {
                return n.children().last().is_some_and(is_task_type);
            }
            _ => None,
        },
    };
    matches!(last, Some("Task" | "ValueTask"))
}

/// The name a call expression invokes (`Foo` in `a.b.Foo<T>(...)`).
fn invoked_name(invocation: &SyntaxNode) -> Option<&str> {
    let callee = invocation.children().first()?;
    match callee {
        SyntaxElement::Token(t) => Some(t.text.as_str()),
        SyntaxElement::Node(n) => match n.kind() {
            SyntaxKind::MemberAccessExpression => split_member_access(n).map(|(_, m)| m.text.as_str()),
            SyntaxKind::GenericName => n
                .children()
                .first()
                .and_then(SyntaxElement::as_token)
                .map(|t| t.text.as_str()),
            _ => None,
        },
    }
}

/// Calls that return a task by convention: `*Async(...)`, `Task.Run`, `WhenAll`, ...
fn is_obviously_async_call(element: &SyntaxElement) -> bool {
    let SyntaxElement::Node(n) = element else {
        return false;
    };
    match n.kind() {
        SyntaxKind::InvocationExpression => invoked_name(n).is_some_and(|name| {
            name.ends_with("Async")
                || matches!(
                    name,
                    "Run" | "StartNew" | "WhenAll" | "WhenAny" | "ContinueWith" | "FromResult"
                        | "Delay" | "ConfigureAwait" | "AsTask" | "Unwrap"
                )
        }),
        SyntaxKind::ParenthesizedExpression => n
            .children()
            .iter()
            .any(|c| matches!(c, SyntaxElement::Node(_)) && is_obviously_async_call(c)),
        _ => false,
    }
}

/// Whether the receiver of `.Result` / `.Wait()` is (very likely) a task: a name declared
/// with a task type, a name that says so (`task`, `_loadTask`, `tcs.Task`), or a call that
/// returns one by convention.
fn looks_like_task(receiver: &SyntaxElement, task_names: &HashSet<String>) -> bool {
    let name_says_task = |name: &str| task_names.contains(name) || name.to_ascii_lowercase().contains("task");
    match receiver {
        SyntaxElement::Token(t) => matches!(t.kind, SyntaxKind::Identifier) && name_says_task(&t.text),
        SyntaxElement::Node(n) => match n.kind() {
            SyntaxKind::MemberAccessExpression => {
                split_member_access(n).is_some_and(|(_, member)| name_says_task(&member.text))
            }
            SyntaxKind::ElementAccessExpression => n
                .children()
                .first()
                .is_some_and(|inner| looks_like_task(inner, task_names)),
            SyntaxKind::InvocationExpression | SyntaxKind::ParenthesizedExpression => {
                is_obviously_async_call(receiver)
            }
            _ => false,
        },
    }
}

/// Returns `true` if `receiver` is a type/namespace path ending in `type_name`
/// (e.g. `DateTime`, `System.DateTime`, `global::System.DateTime`), excluding instance
/// expressions like `this.DateTime` or `GetObj().DateTime`.
fn is_type_receiver(receiver: &SyntaxElement, type_name: &str) -> bool {
    match receiver {
        SyntaxElement::Token(tok) => {
            matches!(tok.kind, SyntaxKind::Identifier | SyntaxKind::ContextualKeyword)
                && tok.text == type_name
        }
        SyntaxElement::Node(node) => match node.kind() {
            SyntaxKind::MemberAccessExpression | SyntaxKind::QualifiedName => {
                let children = node.children();
                if children.len() != 3 {
                    return false;
                }
                let lhs_is_path = is_namespace_or_type_path(&children[0]);
                let op_ok = matches!(
                    &children[1],
                    SyntaxElement::Token(t) if t.kind == SyntaxKind::Dot || t.text == "::"
                );
                let rhs_matches = match &children[2] {
                    SyntaxElement::Token(tok) => tok.text == type_name,
                    SyntaxElement::Node(n) if n.kind() == SyntaxKind::QualifiedName => {
                        is_type_receiver(&children[2], type_name)
                    }
                    _ => false,
                };
                lhs_is_path && op_ok && rhs_matches
            }
            _ => false,
        },
    }
}

fn is_namespace_or_type_path(el: &SyntaxElement) -> bool {
    match el {
        SyntaxElement::Token(tok) => {
            matches!(tok.kind, SyntaxKind::Identifier | SyntaxKind::ContextualKeyword)
        }
        SyntaxElement::Node(node) => match node.kind() {
            SyntaxKind::MemberAccessExpression | SyntaxKind::QualifiedName => {
                let children = node.children();
                children.len() == 3
                    && is_namespace_or_type_path(&children[0])
                    && matches!(
                        &children[1],
                        SyntaxElement::Token(t) if t.kind == SyntaxKind::Dot || t.text == "::"
                    )
                    && is_namespace_or_type_path(&children[2])
            }
            _ => false,
        },
    }
}

fn is_base_receiver(receiver: &SyntaxElement) -> bool {
    matches!(receiver, SyntaxElement::Token(tok) if tok.is_keyword("base"))
}

fn header_declares_httpclient(header: &[SyntaxElement]) -> bool {
    // Skip `await`, `using`, `(`, and local modifiers (`const`, `ref`, `readonly`, `scoped`).
    for el in header {
        if let SyntaxElement::Token(t) = el
            && (t.kind == SyntaxKind::OpenParen
                || t.is_keyword("await")
                || t.is_keyword("using")
                || t.is_keyword("const")
                || t.is_keyword("ref")
                || t.is_keyword("readonly")
                || t.is_keyword("scoped"))
        {
            continue;
        }
        return type_element_base_name(el) == Some("HttpClient");
    }
    false
}

fn is_httpclient_object_creation(node: &SyntaxNode, declared_type_is_httpclient: bool) -> bool {
    // `ObjectCreationExpression`:
    // - Explicit: `[Token("new"), type_el, optional ArgumentList, optional InitializerExpression]`
    // - Target-typed: `[Token("new"), ArgumentList, optional InitializerExpression]`
    let Some(second) = node.children().get(1) else {
        return false;
    };
    if let SyntaxElement::Node(n) = second
        && n.kind() == SyntaxKind::ArgumentList
    {
        return declared_type_is_httpclient;
    }
    type_element_base_name(second) == Some("HttpClient")
}

fn is_side_effect_free(el: &SyntaxElement) -> bool {
    match el {
        SyntaxElement::Token(_) => true,
        SyntaxElement::Node(node) => !node.descendants().any(|n| {
            matches!(
                n.kind(),
                SyntaxKind::InvocationExpression
                    | SyntaxKind::ObjectCreationExpression
                    | SyntaxKind::AwaitExpression
                    | SyntaxKind::AssignmentExpression
                    | SyntaxKind::ThrowExpression
            ) || (matches!(
                n.kind(),
                SyntaxKind::PrefixUnaryExpression | SyntaxKind::PostfixUnaryExpression
            ) && n
                .child_tokens()
                .any(|t| matches!(t.text.as_str(), "++" | "--")))
        }),
    }
}

fn element_non_trivia_tokens(el: &SyntaxElement) -> Vec<(SyntaxKind, &str)> {
    match el {
        SyntaxElement::Token(tok) if tok.kind != SyntaxKind::Eof => {
            vec![(tok.kind, tok.text.as_str())]
        }
        SyntaxElement::Token(_) => Vec::new(),
        SyntaxElement::Node(node) => node.non_trivia_tokens(),
    }
}

/// Computes the byte range to remove a standalone line (for `CSL009` duplicate `using` removal),
/// falling back to `trimmed` if there is other code or an inline comment on the same line.
fn compute_line_removal_range(
    source: &str,
    line_index: &LineIndex,
    trimmed: TextRange,
) -> TextRange {
    if trimmed.is_empty() {
        return trimmed;
    }
    let start_line = line_index.line_col(trimmed.start).line;
    let end_line = line_index.line_col(trimmed.end - 1).line;
    if start_line != end_line {
        return trimmed;
    }
    let Some(line_range) = line_index.line_range(start_line) else {
        return trimmed;
    };
    let before = &source[line_range.start..trimmed.start];
    let after = &source[trimmed.end..line_range.end];
    if before.chars().all(|c| c.is_whitespace()) && after.chars().all(|c| c.is_whitespace()) {
        line_range
    } else {
        trimmed
    }
}

// =============================================================================
// Interpolated string hole extractor (for CSL013)
// =============================================================================

/// Extracts the expression byte ranges `(start, end)` relative to `literal` for each
/// top-level interpolation hole `{expr[,alignment][:format]}` in a C# interpolated string
/// (`$"..."`, `$@"..."`, `@$"..."`, `$"""..."""`, `$$"""..."""`, etc.).
pub(crate) fn extract_interpolation_holes(literal: &str) -> Vec<(usize, usize)> {
    let bytes = literal.as_bytes();
    let mut holes = Vec::new();

    // 1. Raw interpolated string: `$+"""..."""`
    let dollar_count = bytes.iter().take_while(|&&b| b == b'$').count();
    if dollar_count > 0 {
        let quote_count = bytes[dollar_count..]
            .iter()
            .take_while(|&&b| b == b'"')
            .count();
        if quote_count >= 3 {
            extract_raw_interpolation_holes(bytes, dollar_count, quote_count, &mut holes);
            return holes;
        }
    }

    // 2. Regular or verbatim interpolated string: `$"..."`, `$@"..."`, `@$"..."`
    let (prefix_len, is_verbatim) = if literal.starts_with("$@\"") || literal.starts_with("@$\"") {
        (3, true)
    } else if literal.starts_with("$\"") {
        (2, false)
    } else {
        return holes;
    };

    let mut i = prefix_len;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                if bytes.get(i + 1) == Some(&b'{') {
                    i += 2; // escaped `{{`
                } else {
                    i += 1;
                    let hole_start = i;
                    let (expr_end, next_i) = scan_regular_hole(bytes, i, is_verbatim);
                    if let Some(end) = expr_end
                        && end > hole_start
                    {
                        holes.push((hole_start, end));
                    }
                    i = next_i;
                }
            }
            b'}' => {
                if bytes.get(i + 1) == Some(&b'}') {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            b'"' if is_verbatim => {
                if bytes.get(i + 1) == Some(&b'"') {
                    i += 2;
                } else {
                    break;
                }
            }
            b'\\' if !is_verbatim => {
                i = (i + 2).min(bytes.len());
            }
            b'"' => break,
            _ => i += 1,
        }
    }

    holes
}

fn extract_raw_interpolation_holes(
    bytes: &[u8],
    dollar_count: usize,
    quote_count: usize,
    holes: &mut Vec<(usize, usize)>,
) {
    let mut i = dollar_count + quote_count;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let run = bytes[i..].iter().take_while(|&&b| b == b'"').count();
            if run >= quote_count {
                break;
            }
            i += run;
        } else if bytes[i] == b'{' {
            let run = bytes[i..].iter().take_while(|&&b| b == b'{').count();
            i += run;
            if run >= dollar_count {
                let hole_start = i;
                let (expr_end, next_i) = scan_raw_hole(bytes, i, dollar_count);
                if let Some(end) = expr_end
                    && end > hole_start
                {
                    holes.push((hole_start, end));
                }
                i = next_i;
            }
        } else {
            i += 1;
        }
    }
}

fn scan_regular_hole(bytes: &[u8], start: usize, is_verbatim: bool) -> (Option<usize>, usize) {
    let mut i = start;
    let mut brace_depth: usize = 1;
    let mut paren_depth: usize = 0;
    let mut bracket_depth: usize = 0;
    let mut expr_end: Option<usize> = None;

    while i < bytes.len() {
        if let Some(next_i) = skip_nested_string_or_comment(bytes, i) {
            i = next_i;
            continue;
        }
        match bytes[i] {
            b'(' => {
                paren_depth += 1;
                i += 1;
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                i += 1;
            }
            b'[' => {
                bracket_depth += 1;
                i += 1;
            }
            b']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                i += 1;
            }
            b'{' => {
                brace_depth += 1;
                i += 1;
            }
            b'}' => {
                brace_depth -= 1;
                if brace_depth == 0 {
                    if expr_end.is_none() {
                        expr_end = Some(i);
                    }
                    return (expr_end, i + 1);
                }
                i += 1;
            }
            b',' if brace_depth == 1 && paren_depth == 0 && bracket_depth == 0 => {
                if expr_end.is_none() {
                    expr_end = Some(i);
                }
                i += 1;
            }
            b':' if brace_depth == 1
                && paren_depth == 0
                && bracket_depth == 0
                && bytes.get(i + 1) != Some(&b':')
                && (i == 0 || bytes[i - 1] != b':') =>
            {
                if expr_end.is_none() {
                    expr_end = Some(i);
                }
                i += 1;
                // Format specifier runs until closing `}`
                while i < bytes.len() {
                    if bytes[i] == b'}' {
                        return (expr_end, i + 1);
                    }
                    if !is_verbatim && bytes[i] == b'\\' && i + 1 < bytes.len() {
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                return (expr_end, i);
            }
            _ => i += 1,
        }
    }

    (expr_end, i)
}

fn scan_raw_hole(bytes: &[u8], start: usize, dollar_count: usize) -> (Option<usize>, usize) {
    let mut i = start;
    let mut brace_depth: usize = 0;
    let mut paren_depth: usize = 0;
    let mut bracket_depth: usize = 0;
    let mut expr_end: Option<usize> = None;

    while i < bytes.len() {
        if let Some(next_i) = skip_nested_string_or_comment(bytes, i) {
            i = next_i;
            continue;
        }
        match bytes[i] {
            b'(' => {
                paren_depth += 1;
                i += 1;
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                i += 1;
            }
            b'[' => {
                bracket_depth += 1;
                i += 1;
            }
            b']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                i += 1;
            }
            b'{' => {
                brace_depth += 1;
                i += 1;
            }
            b',' if brace_depth == 0 && paren_depth == 0 && bracket_depth == 0 => {
                if expr_end.is_none() {
                    expr_end = Some(i);
                }
                i += 1;
            }
            b':' if brace_depth == 0
                && paren_depth == 0
                && bracket_depth == 0
                && bytes.get(i + 1) != Some(&b':')
                && (i == 0 || bytes[i - 1] != b':') =>
            {
                if expr_end.is_none() {
                    expr_end = Some(i);
                }
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'}' {
                        let run = bytes[i..].iter().take_while(|&&b| b == b'}').count();
                        if run >= dollar_count {
                            return (expr_end, i + dollar_count);
                        }
                        i += run;
                    } else {
                        i += 1;
                    }
                }
                return (expr_end, i);
            }
            b'}' => {
                if brace_depth > 0 {
                    brace_depth -= 1;
                    i += 1;
                } else if paren_depth == 0 && bracket_depth == 0 {
                    let run = bytes[i..].iter().take_while(|&&b| b == b'}').count();
                    if run >= dollar_count {
                        if expr_end.is_none() {
                            expr_end = Some(i);
                        }
                        return (expr_end, i + dollar_count);
                    }
                    i += 1;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }

    (expr_end, i)
}

/// Skips nested string literals, char literals, and comments inside an interpolation hole.
fn skip_nested_string_or_comment(bytes: &[u8], pos: usize) -> Option<usize> {
    let rest = &bytes[pos..];

    // Comments
    if rest.starts_with(b"//") {
        let mut i = pos + 2;
        while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
            i += 1;
        }
        return Some(i);
    }
    if rest.starts_with(b"/*") {
        let mut i = pos + 2;
        while i + 1 < bytes.len() {
            if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                return Some(i + 2);
            }
            i += 1;
        }
        return Some(bytes.len());
    }

    // Char literal
    if rest.starts_with(b"'") {
        let mut i = pos + 1;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                i = (i + 2).min(bytes.len());
            } else if bytes[i] == b'\'' {
                return Some(i + 1);
            } else {
                i += 1;
            }
        }
        return Some(i);
    }

    // Raw string (`"""..."""` or `$+"""..."""`)
    let dollars = rest.iter().take_while(|&&b| b == b'$').count();
    let quotes = rest[dollars..].iter().take_while(|&&b| b == b'"').count();
    if quotes >= 3 {
        let mut i = pos + dollars + quotes;
        while i < bytes.len() {
            if dollars > 0 && bytes[i] == b'{' {
                let run = bytes[i..].iter().take_while(|&&b| b == b'{').count();
                i += run;
                if run >= dollars {
                    let (_, next_i) = scan_raw_hole(bytes, i, dollars);
                    i = next_i;
                }
                continue;
            }
            if bytes[i] == b'"' {
                let run = bytes[i..].iter().take_while(|&&b| b == b'"').count();
                if run >= quotes {
                    return Some(i + run);
                }
                i += run;
            } else {
                i += 1;
            }
        }
        return Some(i);
    }

    // Regular, verbatim, or interpolated string
    let (prefix_len, is_verbatim, is_interpolated) =
        if rest.starts_with(b"$@\"") || rest.starts_with(b"@$\"") {
            (3, true, true)
        } else if rest.starts_with(b"@\"") {
            (2, true, false)
        } else if rest.starts_with(b"$\"") {
            (2, false, true)
        } else if rest.starts_with(b"\"") {
            (1, false, false)
        } else {
            return None;
        };

    let mut i = pos + prefix_len;
    while i < bytes.len() {
        if is_interpolated && bytes[i] == b'{' {
            if bytes.get(i + 1) == Some(&b'{') {
                i += 2;
            } else {
                let (_, next_i) = scan_regular_hole(bytes, i + 1, is_verbatim);
                i = next_i;
            }
            continue;
        }
        if is_verbatim && bytes[i] == b'"' {
            if bytes.get(i + 1) == Some(&b'"') {
                i += 2;
            } else {
                return Some(i + 1);
            }
        } else if !is_verbatim && bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
        } else if bytes[i] == b'"' {
            return Some(i + 1);
        } else {
            i += 1;
        }
    }
    Some(i)
}
