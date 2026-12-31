use std::cell::Cell;
use std::collections::VecDeque;

use crate::{Recovery, SyntaxElement, SyntaxError, SyntaxKind, SyntaxNode, SyntaxToken, TextRange};

const MAX_RECURSION_DEPTH: usize = 1_000;
/// Upper bound for the longest chain of binary/postfix operators folded into one expression
/// tree. Deeper trees would exhaust the stack in recursive tree walks, so (like Roslyn's
/// CS8078 "expression is too long or complex") the expression is reported as an error.
const MAX_EXPRESSION_CHAIN: usize = 20_000;
/// Stack bytes assumed per level of a recursive walk over a deep expression tree.
const STACK_BYTES_PER_TREE_LEVEL: usize = 256;

/// Default stack budget: safe on any thread (Windows main threads have 1 MiB, Rust's
/// spawned threads 2 MiB). See [`set_thread_stack_budget`].
pub const DEFAULT_STACK_BUDGET: usize = 512 * 1024;

thread_local! {
    static STACK_BUDGET: Cell<usize> = const { Cell::new(DEFAULT_STACK_BUDGET) };
}

/// Sets how many bytes of stack the parser of the current thread may use for recursion (and,
/// proportionally, how deep the expression trees it builds may be). Code running on a
/// thread with a large stack can raise it to parse deeply nested sources; beyond the
/// budget, nesting is reported as a syntax error instead of overflowing the stack.
pub fn set_thread_stack_budget(bytes: usize) {
    STACK_BUDGET.with(|budget| budget.set(bytes));
}

/// Approximate current stack position (the address of a local).
fn stack_position() -> usize {
    let marker = 0u8;
    std::ptr::from_ref(std::hint::black_box(&marker)) as usize
}

/// Parses a token stream into a lossless C# `CompilationUnit` CST and any syntax errors.
pub(crate) fn parse_compilation_unit(tokens: Vec<SyntaxToken>) -> (SyntaxNode, Vec<SyntaxError>) {
    let mut parser = Parser::new(tokens);
    let root = parser.parse_compilation_unit_node();
    (root, parser.errors)
}

/// Where the expression at the start of `source` ends, the way Roslyn's parser reads the
/// expression of an interpolation hole: the offset of the token it stops at, or the length
/// of `source` when it reads everything. `None` when it stops anywhere else than at a `,`
/// (alignment), a `:` (format) or the end.
pub(crate) fn interpolation_expression_end(source: &str) -> Option<usize> {
    let mut parser = Parser::new(crate::lexer::tokenize(source));
    parser.parse_expression();
    match parser.current() {
        SyntaxKind::Eof => Some(source.len()),
        SyntaxKind::Comma | SyntaxKind::Colon => Some(parser.current_range().start),
        _ => None,
    }
}

/// See [`Parser::pattern_min_bp`]: equality and tighter operators.
const PATTERN_BP_AFTER_IS: u8 = 17;
/// See [`Parser::pattern_min_bp`]: bitwise `|` and tighter operators.
const PATTERN_BP_NESTED: u8 = 11;

/// The message of a `,` missing between two arguments or parameters (Roslyn's
/// `ParseCommaSeparatedSyntaxList` inserts it before a token that can start the next one).
pub const MISSING_LIST_COMMA: &str = "expected ',' between arguments or parameters";

struct Parser {
    tokens: VecDeque<SyntaxToken>,
    errors: Vec<SyntaxError>,
    steps: usize,
    depth: usize,
    in_query: usize,
    in_switch_arm_when: bool,
    /// Whether a member of a type is being parsed (Roslyn's
    /// `TerminatorState.IsPossibleMemberStartOrStop`), which widens the tokens that end a
    /// statement list (`ends_statement_list`).
    in_type_member: bool,
    /// Conditional expressions of the expression being parsed whose `:` is still to come
    /// (inside their when-true part), for [`Parser::question_bracket_is_ternary`].
    ternary_pending: usize,
    stack_base: usize,
    stack_budget: usize,
    max_expression_chain: usize,
    /// Lowest binary-operator binding power a constant pattern may contain. After `is` it
    /// stops before `|`, `&`, `^` (`x is A | B` is `(x is A) | B`); in case labels, switch
    /// arms and nested subpatterns those operators belong to the constant (`case A | B:`).
    pattern_min_bp: u8,
}

impl Parser {
    fn new(tokens: Vec<SyntaxToken>) -> Self {
        let stack_budget = STACK_BUDGET.with(Cell::get);
        Self {
            tokens: VecDeque::from(tokens),
            errors: Vec::new(),
            steps: 0,
            depth: 0,
            in_query: 0,
            in_switch_arm_when: false,
            in_type_member: false,
            ternary_pending: 0,
            stack_base: stack_position(),
            stack_budget,
            max_expression_chain: (stack_budget / STACK_BYTES_PER_TREE_LEVEL)
                .clamp(64, MAX_EXPRESSION_CHAIN),
            pattern_min_bp: PATTERN_BP_AFTER_IS,
        }
    }

    // -------------------------------------------------------------------------
    // Core token inspection & lossless consumption primitives
    // -------------------------------------------------------------------------

    fn peek(&self, n: usize) -> Option<&SyntaxToken> {
        self.tokens.get(n)
    }

    fn current(&self) -> SyntaxKind {
        self.peek(0).map_or(SyntaxKind::Eof, |t| t.kind)
    }

    fn current_text(&self) -> &str {
        self.peek(0).map_or("", |t| t.text.as_str())
    }

    fn current_range(&self) -> TextRange {
        self.peek(0)
            .map_or(TextRange::new(0, 0), |t| t.range)
    }

    fn at_eof(&self) -> bool {
        self.current() == SyntaxKind::Eof
    }

    fn at(&self, kind: SyntaxKind) -> bool {
        self.current() == kind
    }

    fn at_n(&self, n: usize, kind: SyntaxKind) -> bool {
        self.peek(n).is_some_and(|t| t.kind == kind)
    }

    fn at_text(&self, text: &str) -> bool {
        self.peek(0).is_some_and(|t| t.text == text)
    }

    fn at_n_text(&self, n: usize, text: &str) -> bool {
        self.peek(n).is_some_and(|t| t.text == text)
    }

    fn at_kw(&self, kw: &str) -> bool {
        self.peek(0).is_some_and(|t| t.is_keyword(kw))
    }

    fn at_n_kw(&self, n: usize, kw: &str) -> bool {
        self.peek(n).is_some_and(|t| t.is_keyword(kw))
    }

    fn at_ident_like(&self) -> bool {
        matches!(
            self.current(),
            SyntaxKind::Identifier | SyntaxKind::ContextualKeyword
        )
    }

    fn at_n_ident_like(&self, n: usize) -> bool {
        self.peek(n).is_some_and(|t| {
            matches!(
                t.kind,
                SyntaxKind::Identifier | SyntaxKind::ContextualKeyword
            )
        })
    }

    fn at_gt_split(&self) -> bool {
        self.at(SyntaxKind::Operator)
            && matches!(self.current_text(), ">" | ">>" | ">>>" | ">>=" | ">>>=")
    }

    fn bump(&mut self) -> Option<SyntaxToken> {
        if self.at_eof() {
            return None;
        }
        let tok = self.tokens.pop_front()?;
        self.steps += 1;
        Some(tok)
    }

    fn bump_into(&mut self, children: &mut Vec<SyntaxElement>) -> bool {
        if let Some(tok) = self.bump() {
            children.push(SyntaxElement::Token(tok));
            true
        } else {
            false
        }
    }

    /// Consumes a single `>` token, splitting `>>`, `>>>`, `>>=`, or `>>>=` losslessly
    /// when closing generic type parameter/argument lists.
    fn bump_gt_into(&mut self, children: &mut Vec<SyntaxElement>) -> bool {
        if !self.at_gt_split() {
            return false;
        }
        let tok = self.tokens.pop_front().expect("checked at_gt_split");
        self.steps += 1;

        if tok.text == ">" {
            children.push(SyntaxElement::Token(tok));
            return true;
        }

        let first_end = tok.range.start + 1;
        let first = SyntaxToken {
            kind: SyntaxKind::Operator,
            text: ">".to_string(),
            range: TextRange::new(tok.range.start, first_end),
            leading_trivia: tok.leading_trivia,
            trailing_trivia: Vec::new(),
        };
        let remainder = SyntaxToken {
            kind: SyntaxKind::Operator,
            text: tok.text[1..].to_string(),
            range: TextRange::new(first_end, tok.range.end),
            leading_trivia: Vec::new(),
            trailing_trivia: tok.trailing_trivia,
        };
        self.tokens.push_front(remainder);
        children.push(SyntaxElement::Token(first));
        true
    }

    /// Consumes a single `?` token, splitting `?[ ` losslessly into `?` + `[` when
    /// parsing nullable array types (`object?[]`, `new object?[n]`).
    fn bump_question_split_into(&mut self, children: &mut Vec<SyntaxElement>) -> bool {
        if self.at_text("?") {
            return self.bump_into(children);
        }
        if !self.at_text("?[") {
            return false;
        }
        let tok = self.tokens.pop_front().expect("checked at_text ?[");
        self.steps += 1;

        let first_end = tok.range.start + 1;
        let first = SyntaxToken {
            kind: SyntaxKind::Operator,
            text: "?".to_string(),
            range: TextRange::new(tok.range.start, first_end),
            leading_trivia: tok.leading_trivia,
            trailing_trivia: Vec::new(),
        };
        let remainder = SyntaxToken {
            kind: SyntaxKind::OpenBracket,
            text: "[".to_string(),
            range: TextRange::new(first_end, tok.range.end),
            leading_trivia: Vec::new(),
            trailing_trivia: tok.trailing_trivia,
        };
        self.tokens.push_front(remainder);
        children.push(SyntaxElement::Token(first));
        true
    }

    fn expect_kind(
        &mut self,
        kind: SyntaxKind,
        msg: &str,
        children: &mut Vec<SyntaxElement>,
    ) -> bool {
        if self.at(kind) {
            self.bump_into(children)
        } else {
            self.expected(msg);
            false
        }
    }

    fn expect_text(
        &mut self,
        text: &str,
        msg: &str,
        children: &mut Vec<SyntaxElement>,
    ) -> bool {
        if self.at_text(text) {
            self.bump_into(children)
        } else {
            self.expected(msg);
            false
        }
    }

    fn error(&mut self, msg: impl Into<String>) {
        self.errors.push(SyntaxError {
            message: msg.into(),
            range: self.current_range(),
            recovery: Recovery::None,
        });
    }

    /// Reports a token expected before the current one, which Roslyn's parser would insert
    /// as a zero-width missing token (see [`Recovery::MissingToken`]).
    fn expected(&mut self, msg: impl Into<String>) {
        self.errors.push(SyntaxError {
            message: msg.into(),
            range: self.current_range(),
            recovery: Recovery::MissingToken,
        });
    }

    /// Reports the current token as unexpected and steps over it into `children`, like
    /// Roslyn's parser makes it skipped-tokens trivia (see [`Recovery::SkippedToken`]).
    fn skip_token(&mut self, msg: impl Into<String>, children: &mut Vec<SyntaxElement>) {
        self.errors.push(SyntaxError {
            message: msg.into(),
            range: self.current_range(),
            recovery: Recovery::SkippedToken,
        });
        self.bump_into(children);
    }

    /// Steps over a `;` that Roslyn's `ParseCommaSeparatedSyntaxList` takes for the `,` of a
    /// list that allows it (`allowSemicolonAsSeparator`: initializers and enum members).
    fn bump_semicolon_as_separator(&mut self, children: &mut Vec<SyntaxElement>) {
        self.errors.push(SyntaxError {
            message: "expected ',' instead of ';'".into(),
            range: self.current_range(),
            recovery: Recovery::KeptToken,
        });
        self.bump_into(children);
    }

    /// A `;` after the block body or accessor list of a member: Roslyn's parser keeps it in
    /// the member, with a diagnostic (`EatTokenWithPrejudice(ERR_UnexpectedSemicolon)`).
    fn bump_unexpected_semicolon(&mut self, children: &mut Vec<SyntaxElement>) {
        if self.at(SyntaxKind::Semicolon) {
            self.errors.push(SyntaxError {
                message: "unexpected ';' after a member body".into(),
                range: self.current_range(),
                recovery: Recovery::KeptToken,
            });
            self.bump_into(children);
        }
    }

    fn too_deep(&self) -> bool {
        self.depth >= MAX_RECURSION_DEPTH
            || stack_position().abs_diff(self.stack_base) > self.stack_budget
    }

    // -------------------------------------------------------------------------
    // Compilation unit, using directives, namespaces
    // -------------------------------------------------------------------------

    fn parse_compilation_unit_node(&mut self) -> SyntaxNode {
        let mut children = Vec::new();

        while !self.at_eof() {
            // A stray `}` in the global namespace is skipped (`ParseNamespaceBodyWorker`).
            if self.at(SyntaxKind::CloseBrace) {
                self.skip_token("unexpected '}' in compilation unit", &mut children);
                continue;
            }
            let before = self.steps;
            self.parse_top_level_item(&mut children);
            if self.steps == before {
                self.skip_token("unexpected token in compilation unit", &mut children);
            }
        }

        self.move_members_into_preceding_types(&mut children, 0);

        // Preserve terminal Eof token (with any trailing file trivia) and any leftover tokens.
        while let Some(tok) = self.tokens.pop_front() {
            children.push(SyntaxElement::Token(tok));
        }

        SyntaxNode::new(SyntaxKind::CompilationUnit, children)
    }

    fn parse_top_level_item(&mut self, out: &mut Vec<SyntaxElement>) {
        // `extern alias X;` before any using directive or member (`ScanExternAliasDirective`);
        // after them, it is skipped text (`ERR_ExternAfterElements`).
        if self.at_kw("extern")
            && self.at_n_text(1, "alias")
            && self.at_n(2, SyntaxKind::Identifier)
            && self.at_n(3, SyntaxKind::Semicolon)
        {
            let seen = out.iter().any(|e| {
                e.as_node().is_some_and(|n| {
                    !matches!(n.kind(), SyntaxKind::ExternAliasDirective | SyntaxKind::EmptyStatement)
                })
            });
            if seen {
                for _ in 0..4 {
                    self.skip_token("extern alias after other elements", out);
                }
            } else {
                out.push(SyntaxElement::Node(self.parse_extern_alias_directive()));
            }
            return;
        }
        if self.is_using_directive() {
            out.push(SyntaxElement::Node(self.parse_using_directive()));
        } else if self.at_kw("namespace") {
            out.push(SyntaxElement::Node(self.parse_namespace_declaration()));
        } else if self.is_global_attribute_list() {
            out.push(SyntaxElement::Node(self.parse_attribute_list()));
        } else if self.looks_like_type_declaration() {
            out.push(SyntaxElement::Node(self.parse_type_declaration(Vec::new())));
        } else if self.at_top_level_name_without_declarator() {
            out.push(SyntaxElement::Node(self.parse_top_level_declaration_without_name()));
        } else if self.at_top_level_member_with_modifiers() {
            out.push(self.parse_top_level_member());
        } else {
            out.push(SyntaxElement::Node(self.parse_statement()));
        }
    }

    /// A top-level member whose modifiers (after its attributes) include one that cannot start
    /// a statement (`public`, `override`...). Roslyn's `ParseMemberDeclarationOrStatementCore`
    /// eats the modifiers and, with modifiers, never tries a statement: it reads a member.
    fn at_top_level_member_with_modifiers(&self) -> bool {
        let mut idx = self.skip_attributes_lookahead(0);
        while self.is_member_modifier_at(idx) {
            if self.peek(idx).is_some_and(|t| {
                matches!(
                    t.text.as_str(),
                    "public"
                        | "private"
                        | "protected"
                        | "internal"
                        | "abstract"
                        | "sealed"
                        | "virtual"
                        | "override"
                        | "volatile"
                        | "required"
                )
            }) {
                return true;
            }
            idx += 1;
        }
        false
    }

    /// The member of [`Parser::at_top_level_member_with_modifiers`]. Roslyn first tries a
    /// local function there (its modifiers are not checked by the parser), so a method is a
    /// global statement holding a local function; fields, properties and the like stay
    /// members of the compilation unit.
    fn parse_top_level_member(&mut self) -> SyntaxElement {
        let outer = std::mem::replace(&mut self.in_type_member, false);
        let member = self.parse_member_declaration();
        self.in_type_member = outer;
        match member {
            SyntaxElement::Node(node) if node.kind() == SyntaxKind::MethodDeclaration => {
                SyntaxElement::Node(node.with_kind(SyntaxKind::LocalFunctionStatement))
            }
            other => other,
        }
    }

    /// `Name 43 ...` at the top level: a name followed by a token that ends the expression
    /// `Name` without starting anything else. Roslyn's `ParseMemberDeclarationOrStatementCore`
    /// rejects the statement it gets for it (a lone identifier missing its `;`, kept for
    /// completion, `isAcceptableNonDeclarationStatement`), and after `ParseMemberName` finds no
    /// name, parses a local declaration of type `Name` whose variable name is missing.
    /// A predefined type (`string {0};`) or `const` before the type (`const string {0} = ...`)
    /// goes the same way: Roslyn parses a local declaration statement for it directly, and
    /// at the top level `ParseVariableDeclarators` skips the same tokens after its missing
    /// name.
    fn at_top_level_name_without_declarator(&self) -> bool {
        let start = usize::from(self.at_kw("const"));
        let is_type = self.at_n(start, SyntaxKind::Identifier)
            || (self.is_predefined_type_at(start) && !self.at_n_kw(start, "void"));
        is_type
            && self.peek(start + 1).is_some_and(|t| {
                matches!(
                    t.kind,
                    SyntaxKind::NumericLiteral
                        | SyntaxKind::StringLiteral
                        | SyntaxKind::CharLiteral
                        | SyntaxKind::OpenBrace
                ) || (t.kind.is_keyword() && matches!(t.text.as_str(), "true" | "false" | "null"))
            })
    }

    /// The local declaration of [`Parser::at_top_level_name_without_declarator`]. Like
    /// Roslyn's `ParseVariableDeclarators`, the tokens after the missing name are skipped
    /// (`SkipBadVariableListTokens`) up to a `,` (which starts the next declarator), a `;`, or
    /// what ends a top-level member (`}`, the end of the file, or the start of a namespace
    /// member: `IsNamespaceMemberStartOrStop`), so they can span lines.
    fn parse_top_level_declaration_without_name(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        if self.at_kw("const") {
            self.bump_into(&mut children);
        }
        children.push(self.parse_type());
        self.expected("expected variable name");
        loop {
            if self.at(SyntaxKind::Comma) {
                self.bump_into(&mut children);
                if self.at_ident_like() {
                    self.bump_into(&mut children);
                    if self.at_text("=") {
                        self.bump_into(&mut children);
                        let init = self.parse_variable_initializer();
                        children.push(init);
                    }
                } else {
                    self.expected("expected variable name");
                }
                continue;
            }
            if self.at(SyntaxKind::Semicolon) || self.at_namespace_member_start_or_stop() {
                break;
            }
            while !self.at(SyntaxKind::Comma)
                && !self.at(SyntaxKind::Semicolon)
                && !self.at_namespace_member_start_or_stop()
            {
                self.skip_token("unexpected token in variable declaration", &mut children);
            }
        }
        self.expect_kind(
            SyntaxKind::Semicolon,
            "expected ';' after local declaration",
            &mut children,
        );
        SyntaxNode::new(SyntaxKind::LocalDeclarationStatement, children)
    }

    /// Roslyn's `IsNamespaceMemberStartOrStop` (or the end of the file): `}`, `extern`,
    /// `using`, `namespace`, `partial` before a type or `namespace`, a type keyword, a
    /// modifier of a type declaration, or `[`.
    fn at_namespace_member_start_or_stop(&self) -> bool {
        let Some(tok) = self.peek(0) else {
            return true;
        };
        if tok.text == "partial" {
            return self.peek(1).is_some_and(|next| {
                matches!(
                    next.text.as_str(),
                    "class" | "struct" | "interface" | "enum" | "record" | "union" | "namespace"
                )
            });
        }
        match tok.kind {
            SyntaxKind::Eof | SyntaxKind::CloseBrace | SyntaxKind::OpenBracket => true,
            _ if tok.kind.is_keyword() => {
                matches!(
                    tok.text.as_str(),
                    "extern"
                        | "using"
                        | "namespace"
                        | "enum"
                        | "delegate"
                        | "class"
                        | "interface"
                        | "struct"
                        | "abstract"
                        | "internal"
                        | "new"
                        | "private"
                        | "protected"
                        | "public"
                        | "sealed"
                        | "static"
                        | "unsafe"
                )
            }
            _ => false,
        }
    }

    fn is_global_attribute_list(&self) -> bool {
        self.at(SyntaxKind::OpenBracket)
            && (self.at_n_text(1, "assembly") || self.at_n_text(1, "module"))
            && self.at_n(2, SyntaxKind::Colon)
    }

    /// Distinguishes `using Directive;` / `global using ...;` / `using Alias = Type;`
    /// from `using var x = ...;` and `using (expr) stmt`.
    fn is_using_directive(&self) -> bool {
        let mut idx = 0;
        if self.at_n_kw(idx, "global") {
            idx += 1;
            return self.at_n_kw(idx, "using");
        }
        if !self.at_n_kw(idx, "using") {
            return false;
        }
        idx += 1;
        if self.at_n(idx, SyntaxKind::OpenParen) {
            return false;
        }
        if self.at_n_kw(idx, "static") || self.at_n_kw(idx, "unsafe") {
            return true;
        }
        // `using Alias = Type;` has exactly one identifier before `=`.
        if self.at_n_ident_like(idx) && self.at_n_text(idx + 1, "=") {
            return true;
        }
        // `using var x = ...;` or `using Foo x = ...;` is a local using declaration statement.
        if self.at_n_kw(idx, "var") && self.at_n_ident_like(idx + 1) {
            return false;
        }
        // Scan qualified name: if followed by `;`, it is a using directive.
        if let Some(after_name) = self.scan_qualified_name(idx) {
            return self.at_n(after_name, SyntaxKind::Semicolon);
        }
        false
    }

    fn parse_using_directive(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        if self.at_kw("global") {
            self.bump_into(&mut children);
        }
        self.expect_text("using", "expected 'using'", &mut children);
        if self.at_kw("unsafe") {
            self.bump_into(&mut children);
        }
        if self.at_kw("static") {
            self.bump_into(&mut children);
            if !self.at(SyntaxKind::Semicolon) && !self.at_eof() {
                let ty = self.parse_type();
                children.push(ty);
            }
        } else if self.at_ident_like() && self.at_n_text(1, "=") {
            // Alias directive: `using Alias = Type;`
            self.bump_into(&mut children); // Alias
            self.bump_into(&mut children); // =
            if !self.at(SyntaxKind::Semicolon) && !self.at_eof() {
                let ty = self.parse_type();
                children.push(ty);
            }
        } else if !self.at(SyntaxKind::Semicolon) && !self.at_eof() {
            let name = self.parse_name();
            children.push(name);
        }
        self.expect_kind(
            SyntaxKind::Semicolon,
            "expected ';' after using directive",
            &mut children,
        );
        SyntaxNode::new(SyntaxKind::UsingDirective, children)
    }

    fn parse_namespace_declaration(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("namespace", "expected 'namespace'", &mut children);
        if !self.at(SyntaxKind::OpenBrace) && !self.at(SyntaxKind::Semicolon) && !self.at_eof() {
            let name = self.parse_name();
            children.push(name);
        }

        // File-scoped namespace: `namespace Foo.Bar;`
        if self.at(SyntaxKind::Semicolon) {
            self.bump_into(&mut children);
            let body_start = children.len();
            let mut body = NamespaceBody::default();
            while !self.at_eof() && !self.at(SyntaxKind::CloseBrace) {
                let before = self.steps;
                self.parse_namespace_member(&mut children, &mut body);
                if self.steps == before {
                    self.skip_token("unexpected token in file-scoped namespace", &mut children);
                }
            }
            children.append(&mut body.pending);
            self.move_members_into_preceding_types(&mut children, body_start);
            return SyntaxNode::new(SyntaxKind::FileScopedNamespaceDeclaration, children);
        }

        // Block-scoped namespace: `namespace Foo.Bar { ... }`
        if self.expect_kind(
            SyntaxKind::OpenBrace,
            "expected '{' or ';' in namespace declaration",
            &mut children,
        ) {
            let body_start = children.len();
            let mut body = NamespaceBody::default();
            while !self.at_eof() && !self.at(SyntaxKind::CloseBrace) {
                let before = self.steps;
                self.parse_namespace_member(&mut children, &mut body);
                if self.steps == before {
                    self.skip_token("unexpected token in namespace body", &mut children);
                }
            }
            children.append(&mut body.pending);
            self.move_members_into_preceding_types(&mut children, body_start);
            self.expect_kind(
                SyntaxKind::CloseBrace,
                "expected '}' to close namespace",
                &mut children,
            );
            if self.at(SyntaxKind::Semicolon) {
                self.bump_into(&mut children);
            }
        }

        SyntaxNode::new(SyntaxKind::NamespaceDeclaration, children)
    }

    /// `extern alias X;` (Roslyn's `ParseExternAliasDirective`).
    fn parse_extern_alias_directive(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.bump_into(&mut children); // extern
        self.bump_into(&mut children); // alias
        if self.at_ident_like() {
            self.bump_into(&mut children);
        } else {
            self.expected("expected identifier");
        }
        self.expect_kind(SyntaxKind::Semicolon, "expected ';'", &mut children);
        SyntaxNode::new(SyntaxKind::ExternAliasDirective, children)
    }

    fn parse_namespace_member(&mut self, out: &mut Vec<SyntaxElement>, body: &mut NamespaceBody) {
        if self.at_kw("extern") && self.at_n_text(1, "alias") && !body.seen_past_extern_aliases {
            self.reduce_incomplete_members(out, body);
            out.push(SyntaxElement::Node(self.parse_extern_alias_directive()));
            return;
        }
        if !(self.at(SyntaxKind::Semicolon) || (self.at_kw("extern") && self.at_n_text(1, "alias"))) {
            body.seen_past_extern_aliases = true;
        }
        if self.is_using_directive() {
            self.reduce_incomplete_members(out, body);
            out.push(SyntaxElement::Node(self.parse_using_directive()));
        } else if self.at_kw("namespace") {
            out.append(&mut body.pending);
            out.push(SyntaxElement::Node(self.parse_namespace_declaration()));
            body.seen_members = true;
        } else if self.looks_like_type_declaration() {
            out.append(&mut body.pending);
            out.push(SyntaxElement::Node(self.parse_type_declaration(Vec::new())));
            body.seen_members = true;
        } else if self.at(SyntaxKind::Semicolon) {
            out.push(SyntaxElement::Node(self.parse_empty_statement()));
        } else if self.at_kw("extern") && self.at_n_text(1, "alias") {
            // Not parsed: its tokens are stepped over.
            while !self.at_eof() && !self.at(SyntaxKind::CloseBrace) {
                let semicolon = self.at(SyntaxKind::Semicolon);
                self.skip_token("unexpected token in namespace", out);
                if semicolon {
                    break;
                }
            }
        } else {
            // Like Roslyn's `ParseNamespaceBody`, anything else is read as a member (a method
            // or field in a namespace is the binder's error, not the parser's). An incomplete
            // member before any other member waits: what cannot start a member after it turns
            // it into skipped tokens too.
            let before = self.steps;
            let errors_before = self.errors.len();
            let outer = std::mem::replace(&mut self.in_type_member, false);
            let member = self.parse_member_declaration();
            self.in_type_member = outer;
            if self.steps == before {
                self.reduce_incomplete_members(out, body);
                self.skip_token("unexpected token in namespace", out);
            } else if !body.seen_members
                && matches!(&member, SyntaxElement::Node(n) if n.kind() == SyntaxKind::IncompleteMember)
            {
                if body.pending.is_empty() {
                    body.pending_errors = errors_before;
                }
                body.pending.push(member);
            } else {
                out.append(&mut body.pending);
                out.push(member);
                body.seen_members = true;
            }
        }
    }

    /// Roslyn's `ParseNamespaceBody` recovery for a `}` typed too early: members that are only
    /// valid in a type (methods, fields, properties...) right after a type declaration that
    /// ended with a real `}` (and no `;`) move into it. The `}` becomes skipped-tokens trivia
    /// of the first of them, and the type ends with a missing `}` before the next namespace
    /// member; when nothing follows, it takes the next token if that is a `}` (the
    /// namespace's own, which goes missing then).
    ///
    /// `children[start..]` are the body's elements: member nodes, skipped tokens and the
    /// empty statements csfmt makes of `;` (both trivia in Roslyn's tree).
    fn move_members_into_preceding_types(&mut self, children: &mut Vec<SyntaxElement>, start: usize) {
        let is_type_only_member = |e: &SyntaxElement| {
            e.as_node().is_some_and(|n| {
                matches!(
                    n.kind(),
                    SyntaxKind::ConstructorDeclaration
                        | SyntaxKind::DestructorDeclaration
                        | SyntaxKind::EventDeclaration
                        | SyntaxKind::FieldDeclaration
                        | SyntaxKind::IndexerDeclaration
                        | SyntaxKind::MethodDeclaration
                        | SyntaxKind::OperatorDeclaration
                        | SyntaxKind::PropertyDeclaration
                )
            })
        };
        if !children[start.min(children.len())..].iter().any(is_type_only_member) {
            return;
        }
        let is_trivia = |e: &SyntaxElement| match e {
            SyntaxElement::Token(_) => true,
            SyntaxElement::Node(n) => n.kind() == SyntaxKind::EmptyStatement,
        };
        let mut i = start;
        while i < children.len() {
            let closes_cleanly = children[i].as_node().is_some_and(|n| {
                matches!(
                    n.kind(),
                    SyntaxKind::ClassDeclaration
                        | SyntaxKind::StructDeclaration
                        | SyntaxKind::UnionDeclaration
                        | SyntaxKind::RecordDeclaration
                        | SyntaxKind::InterfaceDeclaration
                ) && n
                    .children()
                    .last()
                    .and_then(SyntaxElement::as_token)
                    .is_some_and(|close| close.kind == SyntaxKind::CloseBrace)
            });
            // (A token skipped right after the type is trailing trivia of its `}`, which then
            // has a diagnostic: the members stay.)
            let first = i + 1;
            if !closes_cleanly || !children.get(first).is_some_and(is_type_only_member) {
                i += 1;
                continue;
            }
            // The run of type-only members (and the trivia between them).
            let mut end = first + 1;
            let mut last_member = first;
            while end < children.len() {
                if is_type_only_member(&children[end]) {
                    last_member = end;
                } else if !is_trivia(&children[end]) {
                    break;
                }
                end += 1;
            }
            let is_last = end == children.len();
            let run_end = if is_last { end } else { last_member + 1 };

            let moved: Vec<SyntaxElement> = children.drain(i + 1..run_end).collect();
            let SyntaxElement::Node(ty) = children.remove(i) else {
                unreachable!("checked above");
            };
            let kind = ty.kind();
            let mut members = ty.into_children();
            if let Some(SyntaxElement::Token(close)) = members.last() {
                self.errors.push(SyntaxError {
                    message: "unexpected '}' before a member".into(),
                    range: close.range,
                    recovery: Recovery::SkippedToken,
                });
            }
            members.extend(moved);
            if is_last {
                if self.at(SyntaxKind::CloseBrace) {
                    self.bump_into(&mut members);
                } else {
                    self.expected("expected '}' to close type body");
                }
            } else if let Some(next) = children[i..].iter().find_map(|e| match e {
                SyntaxElement::Node(n) => n.first_token(),
                SyntaxElement::Token(t) => Some(t),
            }) {
                self.errors.push(SyntaxError {
                    message: "expected '}' to close type body".into(),
                    range: TextRange::new(next.range.start, next.range.start),
                    recovery: Recovery::MissingToken,
                });
            }
            children.insert(i, SyntaxElement::Node(SyntaxNode::new(kind, members)));
            i += 1;
        }
    }

    /// `ReduceIncompleteMembers`: the pending incomplete members of a namespace body become
    /// skipped tokens.
    fn reduce_incomplete_members(&mut self, out: &mut Vec<SyntaxElement>, body: &mut NamespaceBody) {
        if body.pending.is_empty() {
            return;
        }
        // Their missing tokens go with them.
        let mut index = 0;
        self.errors.retain(|e| {
            let keep = index < body.pending_errors || e.recovery != Recovery::MissingToken;
            index += 1;
            keep
        });
        for member in body.pending.drain(..) {
            let SyntaxElement::Node(node) = member else {
                out.push(member);
                continue;
            };
            for token in node.tokens() {
                self.errors.push(SyntaxError {
                    message: "unexpected token in namespace".into(),
                    range: token.range,
                    recovery: Recovery::SkippedToken,
                });
                out.push(SyntaxElement::Token(token.clone()));
            }
        }
    }

    // -------------------------------------------------------------------------
    // Attributes
    // -------------------------------------------------------------------------

    fn parse_attribute_lists(&mut self, out: &mut Vec<SyntaxElement>) {
        while self.at(SyntaxKind::OpenBracket) {
            out.push(SyntaxElement::Node(self.parse_attribute_list()));
        }
    }

    fn parse_attribute_list(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_kind(SyntaxKind::OpenBracket, "expected '['", &mut children);

        // Optional attribute target specifier: `assembly:`, `return:`, `field:`, etc.
        if (self.at_ident_like() || self.at(SyntaxKind::Keyword)) && self.at_n(1, SyntaxKind::Colon)
        {
            self.bump_into(&mut children);
            self.bump_into(&mut children);
        }

        while !self.at_eof() && !self.at(SyntaxKind::CloseBracket) {
            let before = self.steps;
            children.push(SyntaxElement::Node(self.parse_attribute()));
            if self.at(SyntaxKind::Comma) {
                self.bump_into(&mut children);
            } else if !self.at(SyntaxKind::CloseBracket) {
                if self.steps == before {
                    self.expected("expected ',' or ']' in attribute list");
                    self.bump_into(&mut children);
                } else {
                    break;
                }
            }
        }

        self.expect_kind(
            SyntaxKind::CloseBracket,
            "expected ']' to close attribute list",
            &mut children,
        );
        SyntaxNode::new(SyntaxKind::AttributeList, children)
    }

    fn parse_attribute(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        if !self.at(SyntaxKind::CloseBracket) && !self.at(SyntaxKind::Comma) && !self.at_eof() {
            let name = self.parse_name();
            children.push(name);
            if self.at(SyntaxKind::OpenParen) {
                children.push(SyntaxElement::Node(self.parse_argument_list()));
            }
        }
        SyntaxNode::new(SyntaxKind::Attribute, children)
    }

    // -------------------------------------------------------------------------
    // Type Declarations
    // -------------------------------------------------------------------------

    fn looks_like_type_declaration(&self) -> bool {
        let mut idx = self.skip_attributes_lookahead(0);
        while self.is_type_modifier_at(idx) {
            idx += 1;
        }
        self.is_type_decl_keyword_at(idx)
    }

    fn is_type_modifier_at(&self, idx: usize) -> bool {
        self.peek(idx).is_some_and(|t| {
            // C# 15's `closed` (Roslyn's contextual `ClosedKeyword`, read as a modifier before
            // a type declaration whatever the language version, like `file`).
            (t.kind == SyntaxKind::Identifier && t.text == "closed")
                || t.kind.is_keyword()
                && matches!(
                    t.text.as_str(),
                    "public"
                        | "private"
                        | "protected"
                        | "internal"
                        | "static"
                        | "abstract"
                        | "sealed"
                        | "partial"
                        | "unsafe"
                        | "new"
                        | "readonly"
                        | "ref"
                        | "file"
                        | "extern"
                )
        })
    }

    fn is_member_modifier_at(&self, idx: usize) -> bool {
        self.is_type_modifier_at(idx)
            || self.peek(idx).is_some_and(|t| {
                t.kind.is_keyword()
                    && matches!(
                        t.text.as_str(),
                        "virtual"
                            | "override"
                            | "volatile"
                            | "async"
                            | "const"
                            | "required"
                            | "scoped"
                            | "fixed"
                    )
            })
    }

    fn is_type_decl_keyword_at(&self, idx: usize) -> bool {
        self.peek(idx).is_some_and(|t| {
            t.kind.is_keyword()
                && match t.text.as_str() {
                    "class" | "struct" | "record" | "interface" | "enum" => true,
                    // C# 15 `union U(A, B)`: Roslyn reads the contextual keyword as a type
                    // declaration wherever one can start; the name after it keeps `union` as a
                    // type or a member name (`union.M()`, `union u;`) what it was.
                    "union" => self.peek(idx + 1).is_some_and(|n| {
                        matches!(n.kind, SyntaxKind::Identifier | SyntaxKind::ContextualKeyword)
                    }) && !self
                        .peek(idx + 2)
                        .is_some_and(|n| matches!(n.text.as_str(), ";" | "=" | ",")),
                    // `delegate*<...>` is a C# 9 function pointer type, not a delegate declaration.
                    "delegate" => !self.at_n_text(idx + 1, "*"),
                    _ => false,
                }
        })
    }

    fn parse_type_declaration(&mut self, mut children: Vec<SyntaxElement>) -> SyntaxNode {
        if children.is_empty() {
            self.parse_attribute_lists(&mut children);
            while self.is_type_modifier_at(0) {
                self.bump_into(&mut children);
            }
        }

        if self.at_kw("delegate") {
            return self.parse_delegate_declaration(children);
        }
        if self.at_kw("enum") {
            return self.parse_enum_declaration(children);
        }

        let kind = if self.at_kw("class") {
            self.bump_into(&mut children);
            SyntaxKind::ClassDeclaration
        } else if self.at_kw("struct") {
            self.bump_into(&mut children);
            SyntaxKind::StructDeclaration
        } else if self.at_kw("union") {
            self.bump_into(&mut children);
            SyntaxKind::UnionDeclaration
        } else if self.at_kw("record") {
            self.bump_into(&mut children);
            if self.at_kw("class") || self.at_kw("struct") {
                self.bump_into(&mut children);
            }
            SyntaxKind::RecordDeclaration
        } else if self.at_kw("interface") {
            self.bump_into(&mut children);
            SyntaxKind::InterfaceDeclaration
        } else {
            self.expected("expected type declaration keyword");
            if !self.at_eof() {
                self.bump_into(&mut children);
            }
            return SyntaxNode::new(SyntaxKind::Error, children);
        };

        // Type name
        if self.at_ident_like() {
            self.bump_into(&mut children);
        } else {
            self.expected("expected type name");
        }

        // Generic type parameters `<T, U>`
        if self.at_text("<") {
            children.push(SyntaxElement::Node(self.parse_type_parameter_list()));
        }

        // Primary constructor parameter list `(string name)` (C# 9 records, C# 12 classes/structs),
        // or the case types of a union `(Cat, Dog)`, which need no name.
        if self.at(SyntaxKind::OpenParen) {
            children.push(SyntaxElement::Node(if kind == SyntaxKind::UnionDeclaration {
                self.parse_lambda_parameter_list()
            } else {
                self.parse_parameter_list()
            }));
        }

        // Base list `: Base(args), IInterface`
        if self.at(SyntaxKind::Colon) {
            children.push(SyntaxElement::Node(self.parse_base_list()));
        }

        // Generic constraint clauses `where T : class, new()`
        while self.at_kw("where") {
            children.push(SyntaxElement::Node(
                self.parse_type_parameter_constraint_clause(),
            ));
        }

        // Body `{ ... }` or `;`
        if self.at(SyntaxKind::Semicolon) {
            self.bump_into(&mut children);
        } else if self.expect_kind(
            SyntaxKind::OpenBrace,
            "expected '{' or ';' in type declaration",
            &mut children,
        ) {
            while !self.at_eof() && !self.at(SyntaxKind::CloseBrace) {
                // What can start a namespace member but no type member ends the type
                // (`IsNamespaceMemberStartOrStop`): the `}` is missing.
                if self.at_kw("namespace") || self.at_kw("using") {
                    break;
                }
                let before = self.steps;
                let outer = std::mem::replace(&mut self.in_type_member, true);
                let member = self.parse_member_declaration();
                self.in_type_member = outer;
                if self.steps == before {
                    self.skip_token("unexpected token in type body", &mut children);
                } else {
                    children.push(member);
                }
            }
            self.expect_kind(
                SyntaxKind::CloseBrace,
                "expected '}' to close type body",
                &mut children,
            );
            if self.at(SyntaxKind::Semicolon) {
                self.bump_into(&mut children);
            }
        }

        SyntaxNode::new(kind, children)
    }

    fn parse_delegate_declaration(&mut self, mut children: Vec<SyntaxElement>) -> SyntaxNode {
        self.expect_text("delegate", "expected 'delegate'", &mut children);
        if self.at_kw("ref") {
            self.bump_into(&mut children);
            if self.at_kw("readonly") {
                self.bump_into(&mut children);
            }
        }
        let ret_ty = self.parse_type();
        children.push(ret_ty);
        if self.at_ident_like() {
            self.bump_into(&mut children);
        } else {
            self.expected("expected delegate name");
        }
        if self.at_text("<") {
            children.push(SyntaxElement::Node(self.parse_type_parameter_list()));
        }
        if self.at(SyntaxKind::OpenParen) {
            children.push(SyntaxElement::Node(self.parse_parameter_list()));
        }
        while self.at_kw("where") {
            children.push(SyntaxElement::Node(
                self.parse_type_parameter_constraint_clause(),
            ));
        }
        self.expect_kind(
            SyntaxKind::Semicolon,
            "expected ';' after delegate declaration",
            &mut children,
        );
        SyntaxNode::new(SyntaxKind::DelegateDeclaration, children)
    }

    fn parse_enum_declaration(&mut self, mut children: Vec<SyntaxElement>) -> SyntaxNode {
        self.expect_text("enum", "expected 'enum'", &mut children);
        if self.at_ident_like() {
            self.bump_into(&mut children);
        } else {
            self.expected("expected enum name");
        }
        if self.at(SyntaxKind::Colon) {
            children.push(SyntaxElement::Node(self.parse_base_list()));
        }
        if self.at(SyntaxKind::Semicolon) {
            // Declaration without a body, like `class C;` (accepted by Roslyn's parser).
            self.bump_into(&mut children);
            return SyntaxNode::new(SyntaxKind::EnumDeclaration, children);
        }
        if self.expect_kind(
            SyntaxKind::OpenBrace,
            "expected '{' in enum declaration",
            &mut children,
        ) {
            while !self.at_eof() && !self.at(SyntaxKind::CloseBrace) {
                let before = self.steps;
                children.push(SyntaxElement::Node(self.parse_enum_member_declaration()));
                if self.at(SyntaxKind::Comma) {
                    self.bump_into(&mut children);
                } else if self.at(SyntaxKind::Semicolon) {
                    self.bump_semicolon_as_separator(&mut children);
                } else if !self.at(SyntaxKind::CloseBrace) {
                    if self.steps == before {
                        self.skip_token("unexpected token in enum body", &mut children);
                    } else {
                        break;
                    }
                }
            }
            self.expect_kind(
                SyntaxKind::CloseBrace,
                "expected '}' to close enum",
                &mut children,
            );
            if self.at(SyntaxKind::Semicolon) {
                self.bump_into(&mut children);
            }
        }
        SyntaxNode::new(SyntaxKind::EnumDeclaration, children)
    }

    fn parse_enum_member_declaration(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.parse_attribute_lists(&mut children);
        if self.at_ident_like() {
            self.bump_into(&mut children);
        } else {
            self.expected("expected enum member name");
        }
        if self.at_text("=") {
            self.bump_into(&mut children);
            let expr = self.parse_expression();
            children.push(expr);
        }
        SyntaxNode::new(SyntaxKind::EnumMemberDeclaration, children)
    }

    fn parse_base_list(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_kind(SyntaxKind::Colon, "expected ':'", &mut children);
        while !self.at_eof()
            && !self.at(SyntaxKind::OpenBrace)
            && !self.at(SyntaxKind::Semicolon)
            && !self.at_kw("where")
        {
            let before = self.steps;
            let ty = self.parse_type();
            children.push(ty);
            // Primary constructor base call: `record Derived(int X) : Base(X), IFoo`
            if self.at(SyntaxKind::OpenParen) {
                children.push(SyntaxElement::Node(self.parse_argument_list()));
            }
            if self.at(SyntaxKind::Comma) {
                self.bump_into(&mut children);
            } else {
                if self.steps == before {
                    self.skip_token("unexpected token in base list", &mut children);
                }
                break;
            }
        }
        SyntaxNode::new(SyntaxKind::BaseList, children)
    }

    fn parse_type_parameter_list(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("<", "expected '<'", &mut children);
        while !self.at_eof() && !self.at_gt_split() {
            let before = self.steps;
            self.parse_attribute_lists(&mut children);
            if self.at_kw("in") || self.at_kw("out") {
                self.bump_into(&mut children);
            }
            if self.at_ident_like() {
                self.bump_into(&mut children);
            }
            if self.at(SyntaxKind::Comma) {
                self.bump_into(&mut children);
            } else if !self.at_gt_split() {
                if self.steps == before {
                    self.skip_token("unexpected token in type parameter list", &mut children);
                } else {
                    break;
                }
            }
        }
        if !self.bump_gt_into(&mut children) {
            self.expected("expected '>' to close type parameter list");
        }
        SyntaxNode::new(SyntaxKind::TypeParameterList, children)
    }

    fn parse_type_parameter_constraint_clause(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("where", "expected 'where'", &mut children);
        if self.at_ident_like() {
            self.bump_into(&mut children);
        }
        self.expect_kind(
            SyntaxKind::Colon,
            "expected ':' in generic constraint clause",
            &mut children,
        );

        while !self.at_eof()
            && !self.at(SyntaxKind::OpenBrace)
            && !self.at(SyntaxKind::Semicolon)
            && !self.at_text("=>")
            && !self.at_kw("where")
        {
            let before = self.steps;
            if self.at_kw("class") || self.at_kw("struct") || self.at_kw("notnull") || self.at_kw("unmanaged") || self.at_kw("default") {
                self.bump_into(&mut children);
                if self.at_text("?") {
                    self.bump_into(&mut children);
                }
            } else if self.at_kw("new") {
                self.bump_into(&mut children);
                if self.at(SyntaxKind::OpenParen) {
                    self.bump_into(&mut children);
                    self.expect_kind(SyntaxKind::CloseParen, "expected ')' after 'new('", &mut children);
                }
            } else if self.at_kw("allows") {
                // C# 13 anti-constraint: `allows ref struct`
                self.bump_into(&mut children);
                if self.at_kw("ref") {
                    self.bump_into(&mut children);
                }
                if self.at_kw("struct") {
                    self.bump_into(&mut children);
                }
            } else {
                let ty = self.parse_type();
                children.push(ty);
            }

            if self.at(SyntaxKind::Comma) {
                self.bump_into(&mut children);
            } else {
                if self.steps == before {
                    self.skip_token("unexpected token in generic constraint", &mut children);
                }
                break;
            }
        }

        SyntaxNode::new(SyntaxKind::TypeParameterConstraintClause, children)
    }

    // -------------------------------------------------------------------------
    // Member Declarations
    // -------------------------------------------------------------------------

    fn parse_member_declaration(&mut self) -> SyntaxElement {
        if self.at(SyntaxKind::Semicolon) {
            return SyntaxElement::Node(self.parse_empty_statement());
        }

        let mut children = Vec::new();
        self.parse_attribute_lists(&mut children);
        let mod_start = children.len();
        while self.is_member_modifier_at(0) {
            self.bump_into(&mut children);
        }
        let has_modifiers = children.len() > mod_start;

        // 1. Nested type declaration
        if self.is_type_decl_keyword_at(0) {
            return SyntaxElement::Node(self.parse_type_declaration(children));
        }

        // 1b. C# 14 extension block: `extension<T>(Type param) where T : ... { ... }`
        if !has_modifiers && self.looks_like_extension_declaration_at(0) {
            return SyntaxElement::Node(self.parse_extension_declaration(children));
        }

        // 2. Destructor: `~ClassName() { ... }`
        if self.at_text("~") {
            self.bump_into(&mut children);
            if self.at_ident_like() {
                self.bump_into(&mut children);
            }
            if self.at(SyntaxKind::OpenParen) {
                children.push(SyntaxElement::Node(self.parse_parameter_list()));
            }
            self.parse_method_or_accessor_body(&mut children, true);
            return SyntaxElement::Node(SyntaxNode::new(SyntaxKind::DestructorDeclaration, children));
        }

        // 3. Event declaration: `event Handler OnChanged;` or `event Handler OnChanged { add ... remove ... }`
        if self.at_kw("event") {
            self.bump_into(&mut children);
            let ty = self.parse_type();
            children.push(ty);
            self.parse_member_name(&mut children);
            if self.at(SyntaxKind::OpenBrace) {
                children.push(SyntaxElement::Node(self.parse_accessor_list()));
            } else {
                self.parse_field_declarator_tail(&mut children);
            }
            return SyntaxElement::Node(SyntaxNode::new(SyntaxKind::EventDeclaration, children));
        }

        // 4. Conversion operator: `implicit operator int(Foo x) => ...;`, also implemented
        //    explicitly: `static implicit I<C>.operator C(string s)`
        if (self.at_kw("implicit") || self.at_kw("explicit"))
            && (self.at_n_kw(1, "operator") || self.explicit_interface_operator_at(1))
        {
            self.bump_into(&mut children); // implicit / explicit
            if !self.at_kw("operator") {
                self.parse_member_name(&mut children);
            }
            self.bump_into(&mut children); // operator
            if self.at_kw("checked") {
                self.bump_into(&mut children);
            }
            let target_ty = self.parse_type();
            children.push(target_ty);
            if self.at(SyntaxKind::OpenParen) {
                children.push(SyntaxElement::Node(self.parse_parameter_list()));
            }
            self.parse_method_or_accessor_body(&mut children, true);
            return SyntaxElement::Node(SyntaxNode::new(SyntaxKind::OperatorDeclaration, children));
        }

        // 5. Constructor: `Ident(...) [: base(...)] { ... }`
        if self.at_ident_like() && self.at_n(1, SyntaxKind::OpenParen) {
            self.bump_into(&mut children); // ctor name
            children.push(SyntaxElement::Node(self.parse_parameter_list()));
            if self.at(SyntaxKind::Colon) {
                children.push(SyntaxElement::Node(self.parse_constructor_initializer()));
            }
            self.parse_method_or_accessor_body(&mut children, true);
            return SyntaxElement::Node(SyntaxNode::new(
                SyntaxKind::ConstructorDeclaration,
                children,
            ));
        }

        // 6. Member starting with a type (field, property, method, indexer, operator)
        //    Roslyn's `ParseReturnType` does not step over a token that cannot start a type
        //    (punctuation, a literal, a bad token such as the `$` of `$(Name)`): with no
        //    attribute or modifier before it, nothing is parsed and the caller skips the
        //    token (`IsNoneOrIncompleteMember`).
        if children.is_empty()
            && !self.at_eof()
            && !self.current().is_keyword()
            && !self.at_ident_like()
            && !self.at(SyntaxKind::OpenParen)
        {
            return SyntaxElement::Node(SyntaxNode::new(SyntaxKind::IncompleteMember, children));
        }
        // Modifiers then `{` (`public {0} X;` in a template): Roslyn's `ParseReturnType` gives
        // a missing type, `ParseMemberName` a missing name, and the `{` starts the accessor
        // list of a property.
        if has_modifiers && self.at(SyntaxKind::OpenBrace) {
            self.expected("expected type");
            self.expected("expected member name");
            self.parse_property_or_indexer_body(&mut children);
            return SyntaxElement::Node(SyntaxNode::new(SyntaxKind::PropertyDeclaration, children));
        }
        let member_ty = self.parse_type();
        // A one-element tuple type (`(T)`): Roslyn's parser inserts a missing `,` and a missing
        // element before its `)`, and the type's errors keep `(T) {` from looking like a
        // property (`looksLikePropertyType`).
        let one_element_tuple = self.report_one_element_tuple(&member_ty);
        children.push(member_ty);

        // 6a. Overloadable operator: `public static Foo operator +(Foo a, Foo b) => ...;`
        if self.at_operator_keyword() {
            self.parse_operator_declaration_tail(&mut children);
            return SyntaxElement::Node(SyntaxNode::new(SyntaxKind::OperatorDeclaration, children));
        }

        // 6a'. `const T` without a name, outside a type: Roslyn's `ParseConstantFieldDeclaration`
        //      always reads a field (never a property), and at the top level or in a namespace
        //      (`variableDeclarationsExpected` is false) `ParseVariableDeclarators` stops at the
        //      first token after the missing name without skipping anything, so the field ends
        //      with a missing name and a missing `;`, and what follows (`{0}` in a template's
        //      `const string {0} = "{1}";`) is parsed anew.
        if !self.in_type_member
            && children[mod_start..]
                .iter()
                .any(|c| matches!(c, SyntaxElement::Token(t) if t.text == "const"))
            && !self.at_ident_like()
            && !self.at(SyntaxKind::Comma)
            && !self.at(SyntaxKind::Semicolon)
        {
            self.expected("expected variable name");
            self.expected("expected ';' after field declaration");
            return SyntaxElement::Node(SyntaxNode::new(SyntaxKind::FieldDeclaration, children));
        }

        // 6b. Indexer: `public T this[int index] { get; set; }`
        if self.at_kw("this") && self.at_n(1, SyntaxKind::OpenBracket) {
            self.bump_into(&mut children); // this
            children.push(SyntaxElement::Node(self.parse_bracketed_parameter_list()));
            self.parse_property_or_indexer_body(&mut children);
            return SyntaxElement::Node(SyntaxNode::new(SyntaxKind::IndexerDeclaration, children));
        }

        // 6b'. No member name after the type (`T.S = Test(10);` in a type body): like Roslyn,
        //      an incomplete member that ends after the type; the type body steps over what
        //      follows until a member can start. Before `{` or `=>` Roslyn reads a property
        //      with a missing name instead (`Task { get; }`), and `(` / `<` start a recovery
        //      csfmt does not follow, so those (and `int[3] x;`, where csfmt's type stops
        //      before a sized rank) go on as before.
        //      Without modifiers, a type with errors is no property type either: `(T) {` is an
        //      incomplete member and the `{` is skipped.
        let erroneous_property_type = one_element_tuple
            && !has_modifiers
            && (self.at(SyntaxKind::OpenBrace) || self.at_text("=>"));
        if erroneous_property_type
            || (!self.at_ident_like()
                && !self.at_kw("this")
                && !self.at_operator_keyword()
                && !self.at(SyntaxKind::OpenBracket)
                && !self.at(SyntaxKind::OpenBrace)
                && !self.at(SyntaxKind::OpenParen)
                && !self.at_text("=>")
                && !self.at_text("<"))
        {
            self.error("expected member name");
            return SyntaxElement::Node(SyntaxNode::new(SyntaxKind::IncompleteMember, children));
        }

        // 6c. Parse member name (supports explicit interface prefix `IFoo<T>.Bar` or `IFoo.this`)
        let is_explicit_indexer = self.parse_member_name(&mut children);
        if is_explicit_indexer && self.at(SyntaxKind::OpenBracket) {
            children.push(SyntaxElement::Node(self.parse_bracketed_parameter_list()));
            self.parse_property_or_indexer_body(&mut children);
            return SyntaxElement::Node(SyntaxNode::new(SyntaxKind::IndexerDeclaration, children));
        }
        if self.at_operator_keyword() {
            self.parse_operator_declaration_tail(&mut children);
            return SyntaxElement::Node(SyntaxNode::new(SyntaxKind::OperatorDeclaration, children));
        }

        // 6d. Method declaration
        if self.at(SyntaxKind::OpenParen)
            || (self.at_text("<") && self.looks_like_type_param_list_before_paren())
        {
            if self.at_text("<") {
                children.push(SyntaxElement::Node(self.parse_type_parameter_list()));
            }
            if self.at(SyntaxKind::OpenParen) {
                children.push(SyntaxElement::Node(self.parse_parameter_list()));
            }
            while self.at_kw("where") {
                children.push(SyntaxElement::Node(
                    self.parse_type_parameter_constraint_clause(),
                ));
            }
            self.parse_method_or_accessor_body(&mut children, true);
            return SyntaxElement::Node(SyntaxNode::new(SyntaxKind::MethodDeclaration, children));
        }

        // 6e. Property declaration
        if self.at(SyntaxKind::OpenBrace) || self.at_text("=>") {
            self.parse_property_or_indexer_body(&mut children);
            return SyntaxElement::Node(SyntaxNode::new(SyntaxKind::PropertyDeclaration, children));
        }

        // 6f. Field declaration
        self.parse_field_declarator_tail(&mut children);
        SyntaxElement::Node(SyntaxNode::new(SyntaxKind::FieldDeclaration, children))
    }

    /// Returns `true` if the tokens starting at `idx` form a C# 14 `extension` block header:
    /// `extension[<T>](<non-empty receiver>) [where ...] { ... }`.
    fn looks_like_extension_declaration_at(&self, idx: usize) -> bool {
        if !self.at_n_kw(idx, "extension") {
            return false;
        }
        let mut cur = idx + 1;
        if self.at_n_text(cur, "<") {
            let Some(after_tp) = self.scan_angle_brackets(cur) else {
                return false;
            };
            cur = after_tp;
        }
        if !self.at_n(cur, SyntaxKind::OpenParen) || self.at_n(cur + 1, SyntaxKind::CloseParen) {
            return false;
        }
        let Some(after_paren) =
            self.scan_balanced_delim(cur, SyntaxKind::OpenParen, SyntaxKind::CloseParen)
        else {
            return false;
        };
        self.at_n(after_paren, SyntaxKind::OpenBrace) || self.at_n_kw(after_paren, "where")
    }

    fn parse_extension_declaration(&mut self, mut children: Vec<SyntaxElement>) -> SyntaxNode {
        self.expect_text("extension", "expected 'extension'", &mut children);
        if self.at_text("<") {
            children.push(SyntaxElement::Node(self.parse_type_parameter_list()));
        }
        if self.at(SyntaxKind::OpenParen) {
            children.push(SyntaxElement::Node(self.parse_lambda_parameter_list()));
        }
        while self.at_kw("where") {
            children.push(SyntaxElement::Node(
                self.parse_type_parameter_constraint_clause(),
            ));
        }
        if self.expect_kind(
            SyntaxKind::OpenBrace,
            "expected '{' in extension declaration",
            &mut children,
        ) {
            while !self.at_eof() && !self.at(SyntaxKind::CloseBrace) {
                let before = self.steps;
                let outer = std::mem::replace(&mut self.in_type_member, true);
                let member = self.parse_member_declaration();
                self.in_type_member = outer;
                if self.steps == before {
                    self.skip_token("unexpected token in extension body", &mut children);
                } else {
                    children.push(member);
                }
            }
            self.expect_kind(
                SyntaxKind::CloseBrace,
                "expected '}' to close extension body",
                &mut children,
            );
            if self.at(SyntaxKind::Semicolon) {
                self.bump_into(&mut children);
            }
        }
        SyntaxNode::new(SyntaxKind::ExtensionDeclaration, children)
    }

    /// Parses a member name (simple identifier or explicit interface `IFoo<T>.Bar` / `IFoo.this`).
    /// Returns `true` if the final segment is `this` (explicit interface indexer).
    /// Whether lookahead position `idx` starts `Name[<...>].operator` (an explicit interface
    /// prefix of an operator declaration).
    fn explicit_interface_operator_at(&self, mut idx: usize) -> bool {
        loop {
            if !self.at_n_ident_like(idx) {
                return false;
            }
            idx += 1;
            if self.at_n_text(idx, "<") {
                match self.scan_angle_brackets(idx) {
                    Some(after) => idx = after,
                    None => return false,
                }
            }
            if !self.at_n(idx, SyntaxKind::Dot) {
                return false;
            }
            idx += 1;
            if self.at_n_kw(idx, "operator") {
                return true;
            }
        }
    }

    /// `operator` or `checked operator`.
    fn at_operator_keyword(&self) -> bool {
        self.at_kw("operator") || (self.at_kw("checked") && self.at_n_kw(1, "operator"))
    }

    /// From `[checked] operator` to the end of an operator declaration.
    fn parse_operator_declaration_tail(&mut self, children: &mut Vec<SyntaxElement>) {
        if self.at_kw("checked") {
            self.bump_into(children);
        }
        self.bump_into(children); // operator
        if self.at_kw("checked") {
            self.bump_into(children);
        }
        // Operator token (`+`, `==`, `true`, `false`, `>>`, `>>>`, etc.)
        if !self.at(SyntaxKind::OpenParen) && !self.at_eof() {
            self.bump_into(children);
        }
        if self.at(SyntaxKind::OpenParen) {
            children.push(SyntaxElement::Node(self.parse_parameter_list()));
        }
        self.parse_method_or_accessor_body(children, true);
    }

    fn parse_member_name(&mut self, children: &mut Vec<SyntaxElement>) -> bool {
        if self.at_kw("this") {
            self.bump_into(children);
            return true;
        }
        if !self.at_ident_like() {
            return false;
        }
        let mut node = SyntaxElement::Token(self.bump().unwrap());
        loop {
            if self.at_text("::") {
                let mut q = vec![node];
                self.bump_into(&mut q);
                if self.at_ident_like() {
                    self.bump_into(&mut q);
                }
                node = SyntaxElement::Node(SyntaxNode::new(SyntaxKind::QualifiedName, q));
                continue;
            }
            if self.at_text("<") && self.looks_like_explicit_interface_type_args() {
                let mut g = vec![node];
                g.push(SyntaxElement::Node(self.parse_type_argument_list()));
                node = SyntaxElement::Node(SyntaxNode::new(SyntaxKind::GenericName, g));
            }
            if self.at(SyntaxKind::Dot) {
                let mut q = vec![node];
                self.bump_into(&mut q); // .
                if self.at_kw("this") {
                    self.bump_into(&mut q);
                    children.push(SyntaxElement::Node(SyntaxNode::new(
                        SyntaxKind::QualifiedName,
                        q,
                    )));
                    return true;
                }
                if self.at_operator_keyword() {
                    // Explicit interface operator: `static C I<C>.operator +(C l, C r)`.
                    children.push(SyntaxElement::Node(SyntaxNode::new(
                        SyntaxKind::QualifiedName,
                        q,
                    )));
                    return false;
                }
                if self.at_ident_like() {
                    self.bump_into(&mut q);
                }
                node = SyntaxElement::Node(SyntaxNode::new(SyntaxKind::QualifiedName, q));
            } else {
                break;
            }
        }
        children.push(node);
        false
    }

    /// Checks if `<...>` is followed by `.` (meaning explicit interface like `IFoo<int>.Bar`),
    /// rather than a method's own generic parameter list `Bar<T>(...)`.
    fn looks_like_explicit_interface_type_args(&self) -> bool {
        if let Some(after) = self.scan_angle_brackets(0) {
            self.at_n(after, SyntaxKind::Dot)
        } else {
            false
        }
    }

    fn looks_like_type_param_list_before_paren(&self) -> bool {
        if let Some(after) = self.scan_angle_brackets(0) {
            self.at_n(after, SyntaxKind::OpenParen)
        } else {
            false
        }
    }

    fn parse_constructor_initializer(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_kind(SyntaxKind::Colon, "expected ':'", &mut children);
        if self.at_kw("base") || self.at_kw("this") {
            self.bump_into(&mut children);
        } else {
            self.expected("expected 'base' or 'this'");
        }
        if self.at(SyntaxKind::OpenParen) {
            children.push(SyntaxElement::Node(self.parse_argument_list()));
        }
        SyntaxNode::new(SyntaxKind::ConstructorInitializer, children)
    }

    /// The body of a method, constructor, operator, accessor or local function. Except for a
    /// local function, a `;` after a block body belongs to the member, with a diagnostic
    /// (`ParseBlockAndExpressionBodiesWithSemicolon`, `parseSemicolonAfterBlock`).
    fn parse_method_or_accessor_body(
        &mut self,
        children: &mut Vec<SyntaxElement>,
        semicolon_after_block: bool,
    ) {
        if !self.at(SyntaxKind::OpenBrace)
            && !self.at_text("=>")
            && !self.at(SyntaxKind::Semicolon)
            && self.token_starts_else_or_elif_branch(0)
        {
            self.consume_preprocessor_alt_branch(children);
        }
        if self.at(SyntaxKind::OpenBrace) {
            children.push(SyntaxElement::Node(self.parse_block()));
            if semicolon_after_block {
                self.bump_unexpected_semicolon(children);
            }
        } else if self.at_text("=>") {
            children.push(SyntaxElement::Node(self.parse_arrow_expression_clause()));
            self.expect_kind(
                SyntaxKind::Semicolon,
                "expected ';' after expression body",
                children,
            );
            if self.token_starts_else_or_elif_branch(0) && !self.looks_like_type_member_start() {
                self.consume_preprocessor_alt_branch(children);
            }
        } else {
            self.expect_kind(
                SyntaxKind::Semicolon,
                "expected '{', '=>', or ';'",
                children,
            );
        }
    }

    fn parse_property_or_indexer_body(&mut self, children: &mut Vec<SyntaxElement>) {
        if !self.at(SyntaxKind::OpenBrace)
            && !self.at_text("=>")
            && self.token_starts_else_or_elif_branch(0)
        {
            self.consume_preprocessor_alt_branch(children);
        }
        if self.at(SyntaxKind::OpenBrace) {
            children.push(SyntaxElement::Node(self.parse_accessor_list()));
            if self.at_text("=") {
                self.bump_into(children);
                let expr = self.parse_expression();
                children.push(expr);
                self.expect_kind(
                    SyntaxKind::Semicolon,
                    "expected ';' after property initializer",
                    children,
                );
            } else {
                self.bump_unexpected_semicolon(children);
            }
        } else if self.at_text("=>") {
            children.push(SyntaxElement::Node(self.parse_arrow_expression_clause()));
            self.expect_kind(
                SyntaxKind::Semicolon,
                "expected ';' after expression-bodied property",
                children,
            );
            if self.token_starts_else_or_elif_branch(0) && !self.looks_like_type_member_start() {
                self.consume_preprocessor_alt_branch(children);
            }
        }
    }

    fn parse_accessor_list(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_kind(SyntaxKind::OpenBrace, "expected '{'", &mut children);
        // Roslyn's `ParseAccessorList`: what cannot start an accessor is skipped
        // (`SkipBadAccessorListTokens`) up to a token that ends the list with a missing `}`
        // (`IsTerminator`): the start of a type member or of a namespace member.
        while !self.at_eof() && !self.at(SyntaxKind::CloseBrace) {
            if !self.is_possible_accessor() {
                if self.at_namespace_member_start_or_stop()
                    || (self.in_type_member && self.can_start_member())
                {
                    break;
                }
                self.skip_token("unexpected token in accessor list", &mut children);
                continue;
            }
            let before = self.steps;
            children.push(SyntaxElement::Node(self.parse_accessor_declaration()));
            if self.steps == before {
                self.skip_token("unexpected token in accessor list", &mut children);
            }
        }
        self.expect_kind(
            SyntaxKind::CloseBrace,
            "expected '}' to close accessor list",
            &mut children,
        );
        SyntaxNode::new(SyntaxKind::AccessorList, children)
    }

    /// Roslyn's `IsPossibleAccessor`: an identifier (`get`...), `[`, `{`, `;`, or modifiers
    /// followed by an accessor keyword, a `}` or the end of the file
    /// (`IsPossibleAccessorModifier`).
    fn is_possible_accessor(&self) -> bool {
        if self.at_ident_like()
            || matches!(
                self.current(),
                SyntaxKind::OpenBracket | SyntaxKind::OpenBrace | SyntaxKind::Semicolon
            )
        {
            return true;
        }
        let is_modifier = |idx: usize| {
            self.peek(idx).is_some_and(|t| {
                t.kind.is_keyword()
                    && matches!(
                        t.text.as_str(),
                        "public"
                            | "private"
                            | "protected"
                            | "internal"
                            | "static"
                            | "abstract"
                            | "sealed"
                            | "virtual"
                            | "override"
                            | "extern"
                            | "new"
                            | "readonly"
                            | "volatile"
                            | "unsafe"
                            | "async"
                            | "ref"
                            | "required"
                    )
            })
        };
        if !is_modifier(0) {
            return false;
        }
        let mut idx = 1;
        while is_modifier(idx) {
            idx += 1;
        }
        self.peek(idx).is_none_or(|t| {
            matches!(t.kind, SyntaxKind::CloseBrace | SyntaxKind::Eof)
                || matches!(t.text.as_str(), "get" | "set" | "init" | "add" | "remove")
        })
    }

    /// Roslyn's `CanStartMember`.
    fn can_start_member(&self) -> bool {
        let Some(t) = self.peek(0) else {
            return false;
        };
        match t.kind {
            SyntaxKind::Identifier
            | SyntaxKind::OpenBracket
            | SyntaxKind::OpenParen => true,
            SyntaxKind::Operator => t.text == "~",
            _ if t.kind.is_keyword() => matches!(
                t.text.as_str(),
                "abstract"
                    | "bool"
                    | "byte"
                    | "char"
                    | "class"
                    | "const"
                    | "decimal"
                    | "delegate"
                    | "double"
                    | "enum"
                    | "event"
                    | "extern"
                    | "fixed"
                    | "float"
                    | "int"
                    | "interface"
                    | "internal"
                    | "long"
                    | "new"
                    | "object"
                    | "override"
                    | "private"
                    | "protected"
                    | "public"
                    | "readonly"
                    | "sbyte"
                    | "sealed"
                    | "short"
                    | "static"
                    | "string"
                    | "struct"
                    | "uint"
                    | "ulong"
                    | "unsafe"
                    | "ushort"
                    | "virtual"
                    | "void"
                    | "volatile"
                    | "implicit"
                    | "explicit"
                    | "ref"
            ),
            _ => false,
        }
    }

    fn parse_accessor_declaration(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.parse_attribute_lists(&mut children);
        while self.peek(0).is_some_and(|t| {
            t.kind.is_keyword()
                && matches!(
                    t.text.as_str(),
                    "private" | "protected" | "internal" | "readonly"
                )
        }) {
            self.bump_into(&mut children);
        }
        if self.at_kw("get")
            || self.at_kw("set")
            || self.at_kw("init")
            || self.at_kw("add")
            || self.at_kw("remove")
        {
            self.bump_into(&mut children);
            self.parse_method_or_accessor_body(&mut children, true);
        } else if self.at_ident_like() {
            // Another name (`{Name}` in a template): Roslyn keeps it as the name of an
            // `UnknownAccessorDeclaration` (with `ERR_GetOrSetExpected` on it), which only
            // takes a body when `{`, `=>` or `;` follows.
            self.errors.push(SyntaxError {
                message: "expected accessor ('get', 'set', 'init', 'add', 'remove')".into(),
                range: self.current_range(),
                recovery: Recovery::KeptToken,
            });
            self.bump_into(&mut children);
            if self.at(SyntaxKind::OpenBrace) || self.at_text("=>") || self.at(SyntaxKind::Semicolon) {
                self.parse_method_or_accessor_body(&mut children, true);
            }
        } else if !self.at(SyntaxKind::CloseBrace) && !self.at_eof() {
            self.expected("expected accessor ('get', 'set', 'init', 'add', 'remove')");
            self.bump_into(&mut children);
        }
        SyntaxNode::new(SyntaxKind::AccessorDeclaration, children)
    }

    fn parse_arrow_expression_clause(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("=>", "expected '=>'", &mut children);
        if !self.at(SyntaxKind::Semicolon) && !self.at_eof() {
            let expr = self.parse_expression();
            children.push(expr);
        }
        SyntaxNode::new(SyntaxKind::ArrowExpressionClause, children)
    }

    fn parse_field_declarator_tail(&mut self, children: &mut Vec<SyntaxElement>) {
        // Optional fixed buffer size: `fixed byte buf[16];`
        if self.at(SyntaxKind::OpenBracket) {
            children.push(SyntaxElement::Node(self.parse_bracketed_argument_list()));
        }
        if self.at_text("=") {
            self.bump_into(children);
            let expr = self.parse_variable_initializer();
            children.push(expr);
        }
        while self.at(SyntaxKind::Comma) {
            self.bump_into(children);
            if self.at_ident_like() {
                self.bump_into(children);
            }
            if self.at(SyntaxKind::OpenBracket) {
                children.push(SyntaxElement::Node(self.parse_bracketed_argument_list()));
            }
            if self.at_text("=") {
                self.bump_into(children);
                let expr = self.parse_variable_initializer();
                children.push(expr);
            }
        }
        self.expect_kind(
            SyntaxKind::Semicolon,
            "expected ';' after field declaration",
            children,
        );
    }

    fn parse_variable_initializer(&mut self) -> SyntaxElement {
        if self.at(SyntaxKind::OpenBrace) {
            SyntaxElement::Node(self.parse_initializer_expression(false))
        } else {
            self.parse_expression()
        }
    }

    // -------------------------------------------------------------------------
    // Parameters & Arguments
    // -------------------------------------------------------------------------

    fn parse_parameter_list(&mut self) -> SyntaxNode {
        self.parse_parameter_list_ex(false)
    }

    /// The parameter list of a lambda or an extension block, whose parameters need no name:
    /// a lone identifier is the parameter's name (a lambda's) or its type (Roslyn's
    /// `forExtensionOrUnion`).
    fn parse_lambda_parameter_list(&mut self) -> SyntaxNode {
        self.parse_parameter_list_ex(true)
    }

    fn parse_parameter_list_ex(&mut self, names_optional: bool) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_kind(SyntaxKind::OpenParen, "expected '('", &mut children);
        while !self.at_eof() && !self.at(SyntaxKind::CloseParen) {
            let before = self.steps;
            children.push(SyntaxElement::Node(self.parse_parameter(names_optional)));
            if self.at(SyntaxKind::Comma) {
                self.bump_into(&mut children);
            } else if !self.at(SyntaxKind::CloseParen) {
                if self.steps == before {
                    self.skip_token("unexpected token in parameter list", &mut children);
                } else if !self.recover_parameter_separator(SyntaxKind::CloseParen, &mut children) {
                    break;
                }
            }
        }
        self.expect_kind(
            SyntaxKind::CloseParen,
            "expected ')' to close parameter list",
            &mut children,
        );
        SyntaxNode::new(SyntaxKind::ParameterList, children)
    }

    fn parse_bracketed_parameter_list(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_kind(SyntaxKind::OpenBracket, "expected '['", &mut children);
        while !self.at_eof() && !self.at(SyntaxKind::CloseBracket) {
            let before = self.steps;
            children.push(SyntaxElement::Node(self.parse_parameter(false)));
            if self.at(SyntaxKind::Comma) {
                self.bump_into(&mut children);
            } else if !self.at(SyntaxKind::CloseBracket) {
                if self.steps == before {
                    self.skip_token("unexpected token in indexer parameter list", &mut children);
                } else if !self.recover_parameter_separator(SyntaxKind::CloseBracket, &mut children)
                {
                    break;
                }
            }
        }
        self.expect_kind(
            SyntaxKind::CloseBracket,
            "expected ']' to close indexer parameter list",
            &mut children,
        );
        SyntaxNode::new(SyntaxKind::BracketedParameterList, children)
    }

    /// After a parameter that no `,` or closer follows, Roslyn's `ParseCommaSeparatedSyntaxList`
    /// in `ParseParameterList`: a token that can start a parameter (`IsPossibleParameter`)
    /// follows a missing `,`; other tokens are skipped up to a `,` or a parameter start.
    /// Returns `false` when the list ends there instead: at `close`, or a terminator
    /// (`IsEndOfParameterList`, a member start, `}`).
    fn recover_parameter_separator(
        &mut self,
        close: SyntaxKind,
        children: &mut Vec<SyntaxElement>,
    ) -> bool {
        if self.is_possible_parameter_at(0) {
            self.expected(MISSING_LIST_COMMA);
            return true;
        }
        while !self.at_eof() && !self.at(SyntaxKind::Comma) && !self.is_possible_parameter_at(0) {
            if self.at(close)
                || matches!(
                    self.current(),
                    SyntaxKind::CloseParen
                        | SyntaxKind::CloseBracket
                        | SyntaxKind::Semicolon
                        | SyntaxKind::CloseBrace
                        // (`IsEndOfMethodSignature`)
                        | SyntaxKind::OpenBrace
                )
                || self.at_argument_list_terminator()
            {
                return false;
            }
            self.skip_token("unexpected token in parameter list", children);
        }
        if self.at(SyntaxKind::Comma) {
            self.bump_into(children);
        }
        !self.at_eof()
    }

    /// Roslyn's `IsPossibleParameter`.
    fn is_possible_parameter_at(&self, idx: usize) -> bool {
        let Some(tok) = self.peek(idx) else {
            return false;
        };
        match tok.kind {
            SyntaxKind::OpenBracket | SyntaxKind::OpenParen => true,
            SyntaxKind::Identifier | SyntaxKind::ContextualKeyword => true,
            SyntaxKind::Keyword => {
                matches!(
                    tok.text.as_str(),
                    "__arglist" | "this" | "params" | "ref" | "out" | "in" | "readonly" | "scoped"
                ) || (tok.text == "delegate" && self.at_n_text(idx + 1, "*"))
                    || self.is_roslyn_predefined_type_at(idx)
            }
            _ => false,
        }
    }

    /// A parameter. Unless `names_optional`, a parameter missing its name gets a missing
    /// identifier, like Roslyn's `ParseParameter` (`M(int, string)` while typing).
    fn parse_parameter(&mut self, names_optional: bool) -> SyntaxNode {
        let mut children = Vec::new();
        self.parse_attribute_lists(&mut children);
        while self.peek(0).is_some_and(|t| {
            t.kind.is_keyword()
                && matches!(
                    t.text.as_str(),
                    "this" | "params" | "ref" | "out" | "in" | "scoped" | "readonly"
                )
        }) {
            self.bump_into(&mut children);
        }

        // Untyped lambda parameter `(x, y) => ...` or typed parameter `(int x = 0)`
        if self.at_ident_like()
            && matches!(
                self.peek(1).map(|t| t.kind),
                Some(SyntaxKind::Comma | SyntaxKind::CloseParen | SyntaxKind::CloseBracket)
            )
        {
            let arglist = self.at_text("__arglist");
            self.bump_into(&mut children);
            if !names_optional && !arglist {
                self.expected("expected parameter name");
            }
        } else if !self.at(SyntaxKind::CloseParen)
            && !self.at(SyntaxKind::CloseBracket)
            && !self.at(SyntaxKind::Comma)
            && !self.at_eof()
        {
            let ty = self.parse_type();
            children.push(ty);
            if self.at_ident_like() {
                self.bump_into(&mut children);
            } else if !names_optional
                && matches!(
                    self.current(),
                    SyntaxKind::Comma | SyntaxKind::CloseParen | SyntaxKind::CloseBracket
                )
            {
                self.expected("expected parameter name");
            }
        }

        if self.at_text("=") {
            self.bump_into(&mut children);
            let default_expr = self.parse_expression();
            children.push(default_expr);
        }
        SyntaxNode::new(SyntaxKind::Parameter, children)
    }

    fn parse_argument_list(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        let prev_when = self.in_switch_arm_when;
        self.in_switch_arm_when = false;
        self.expect_kind(SyntaxKind::OpenParen, "expected '('", &mut children);
        // A `}` ends the list (missing `)`): Roslyn's `SkipBadArgumentListTokens` stops at a
        // terminator, and a `}` is one in any type or namespace (`IsPossibleMemberStartOrStop`,
        // `IsNamespaceMemberStartOrStop`).
        while !self.at_eof() && !self.at(SyntaxKind::CloseParen) && !self.at(SyntaxKind::CloseBrace)
        {
            let before = self.steps;
            children.push(SyntaxElement::Node(self.parse_argument()));
            if self.at(SyntaxKind::Comma) {
                self.bump_into(&mut children);
            } else if !self.at(SyntaxKind::CloseParen) {
                if self.steps == before {
                    self.skip_token("unexpected token in argument list", &mut children);
                } else if !self.recover_argument_separator(&mut children) {
                    break;
                }
            }
        }
        self.expect_kind(
            SyntaxKind::CloseParen,
            "expected ')' to close argument list",
            &mut children,
        );
        self.in_switch_arm_when = prev_when;
        SyntaxNode::new(SyntaxKind::ArgumentList, children)
    }

    /// After an argument that no `,` or closer follows, Roslyn's `ParseCommaSeparatedSyntaxList`:
    /// a token that can start an argument (`IsPossibleArgumentExpression`) follows a missing
    /// `,`; other tokens are skipped (`SkipBadArgumentListTokens`) up to a `,` (eaten) or an
    /// argument start. Returns `false` when the list ends there instead: at `)`, `]`, `;`, `}`
    /// or another terminator (the closer is then missing).
    fn recover_argument_separator(&mut self, children: &mut Vec<SyntaxElement>) -> bool {
        if self.is_possible_argument_at(0) {
            self.expected(MISSING_LIST_COMMA);
            return true;
        }
        let mut skipped = false;
        while !self.at_eof() && !self.at(SyntaxKind::Comma) && !self.is_possible_argument_at(0) {
            if matches!(
                self.current(),
                SyntaxKind::CloseParen
                    | SyntaxKind::CloseBracket
                    | SyntaxKind::Semicolon
                    | SyntaxKind::CloseBrace
                    | SyntaxKind::OpenBrace
            ) || self.at_argument_list_terminator()
            {
                return false;
            }
            self.skip_token("unexpected token in argument list", children);
            skipped = true;
        }
        if self.at(SyntaxKind::Comma) {
            self.bump_into(children);
        }
        skipped || !self.at_eof()
    }

    /// `IsTerminator` inside a list of a member or a statement: a token that starts a member
    /// (`IsPossibleMemberStartOrStop`) or a statement (`IsPossibleStatementStartOrStop`)
    /// ends the list.
    fn at_argument_list_terminator(&self) -> bool {
        self.peek(0).is_some_and(|t| {
            t.kind == SyntaxKind::Keyword
                && matches!(
                    t.text.as_str(),
                    "if" | "else"
                        | "while"
                        | "for"
                        | "foreach"
                        | "do"
                        | "switch"
                        | "case"
                        | "try"
                        | "catch"
                        | "finally"
                        | "lock"
                        | "return"
                        | "goto"
                        | "break"
                        | "continue"
                        | "fixed"
                        | "public"
                        | "private"
                        | "protected"
                        | "internal"
                        | "class"
                        | "struct"
                        | "interface"
                        | "enum"
                        | "namespace"
                        | "abstract"
                        | "sealed"
                        | "override"
                        | "virtual"
                        | "event"
                        | "const"
                        | "readonly"
                        | "volatile"
                        | "extern"
                        | "implicit"
                        | "explicit"
                        | "operator"
                        | "using"
                )
        })
    }

    /// Roslyn's `IsPossibleArgumentExpression`: an argument ref kind or `IsPossibleExpression`
    /// (an identifier, a literal, `(`, `[`, an expression keyword, a predefined type, or a
    /// unary, binary or assignment operator).
    fn is_possible_argument_at(&self, idx: usize) -> bool {
        let Some(tok) = self.peek(idx) else {
            return false;
        };
        match tok.kind {
            SyntaxKind::Identifier
            | SyntaxKind::ContextualKeyword
            | SyntaxKind::NumericLiteral
            | SyntaxKind::StringLiteral
            | SyntaxKind::CharLiteral
            | SyntaxKind::OpenParen
            | SyntaxKind::OpenBracket => true,
            SyntaxKind::Keyword => {
                matches!(
                    tok.text.as_str(),
                    "typeof"
                        | "default"
                        | "sizeof"
                        | "__makeref"
                        | "__reftype"
                        | "checked"
                        | "unchecked"
                        | "unsafe"
                        | "__refvalue"
                        | "__arglist"
                        | "base"
                        | "false"
                        | "this"
                        | "true"
                        | "null"
                        | "new"
                        | "delegate"
                        | "throw"
                        | "stackalloc"
                        | "ref"
                        | "out"
                        | "in"
                        | "is"
                        | "as"
                ) || self.is_roslyn_predefined_type_at(idx)
            }
            SyntaxKind::Operator => matches!(
                tok.text.as_str(),
                "+" | "-"
                    | "!"
                    | "~"
                    | "++"
                    | "--"
                    | "&"
                    | "*"
                    | "^"
                    | ".."
                    | "::"
                    | "/"
                    | "%"
                    | "<<"
                    | ">>"
                    | ">>>"
                    | "<"
                    | ">"
                    | "<="
                    | ">="
                    | "=="
                    | "!="
                    | "|"
                    | "&&"
                    | "||"
                    | "??"
                    | "="
                    | "+="
                    | "-="
                    | "*="
                    | "/="
                    | "%="
                    | "&="
                    | "|="
                    | "^="
                    | "<<="
                    | ">>="
                    | ">>>="
                    | "??="
            ),
            _ => false,
        }
    }

    fn parse_bracketed_argument_list(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        let prev_when = self.in_switch_arm_when;
        self.in_switch_arm_when = false;
        if self.at_text("?[") || self.at(SyntaxKind::OpenBracket) {
            self.bump_into(&mut children);
        } else {
            self.expected("expected '['");
        }
        while !self.at_eof()
            && !self.at(SyntaxKind::CloseBracket)
            && !self.at(SyntaxKind::CloseBrace)
        {
            let before = self.steps;
            children.push(SyntaxElement::Node(self.parse_argument()));
            if self.at(SyntaxKind::Comma) {
                self.bump_into(&mut children);
            } else if !self.at(SyntaxKind::CloseBracket) {
                if self.steps == before {
                    self.skip_token("unexpected token in bracketed argument list", &mut children);
                } else if !self.recover_argument_separator(&mut children) {
                    break;
                }
            }
        }
        self.expect_kind(
            SyntaxKind::CloseBracket,
            "expected ']' to close bracketed argument list",
            &mut children,
        );
        self.in_switch_arm_when = prev_when;
        SyntaxNode::new(SyntaxKind::BracketedArgumentList, children)
    }

    fn parse_argument(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        // Named argument: `name: expr`
        if self.at_ident_like() && self.at_n(1, SyntaxKind::Colon) {
            self.bump_into(&mut children);
            self.bump_into(&mut children);
        }
        // Argument modifier: `ref`, `out`, `in`, `ref readonly`
        if self.at_kw("ref") || self.at_kw("out") || self.at_kw("in") {
            self.bump_into(&mut children);
            if self.at_kw("readonly") {
                self.bump_into(&mut children);
            }
            // Out-var / inline out declaration: `out int x` or `out var x`
            if self.looks_like_inline_out_decl() {
                let ty = self.parse_type();
                children.push(ty);
                if self.at_ident_like() {
                    self.bump_into(&mut children);
                }
                return SyntaxNode::new(SyntaxKind::Argument, children);
            }
        }
        if !self.at(SyntaxKind::CloseParen)
            && !self.at(SyntaxKind::CloseBracket)
            && !self.at(SyntaxKind::Comma)
            && !self.at_eof()
        {
            let expr = self.parse_expression();
            children.push(expr);
        }
        SyntaxNode::new(SyntaxKind::Argument, children)
    }

    fn looks_like_inline_out_decl(&self) -> bool {
        if let Some(after_ty) = self.scan_type_lookahead(0) {
            return self.at_n_ident_like(after_ty)
                && matches!(
                    self.peek(after_ty + 1).map(|t| t.kind),
                    Some(SyntaxKind::Comma | SyntaxKind::CloseParen | SyntaxKind::CloseBracket)
                );
        }
        false
    }

    // -------------------------------------------------------------------------
    // Types & Names
    // -------------------------------------------------------------------------

    fn parse_name(&mut self) -> SyntaxElement {
        if self.too_deep() {
            if let Some(tok) = self.bump() {
                return SyntaxElement::Token(tok);
            }
            return SyntaxElement::Node(SyntaxNode::new(SyntaxKind::Error, Vec::new()));
        }
        self.depth += 1;
        let res = self.parse_name_inner();
        self.depth -= 1;
        res
    }

    fn parse_name_inner(&mut self) -> SyntaxElement {
        let mut node = self.parse_simple_name();
        loop {
            if self.at_text("::") || self.at(SyntaxKind::Dot) {
                let mut children = vec![node];
                self.bump_into(&mut children);
                children.push(self.parse_simple_name());
                node = SyntaxElement::Node(SyntaxNode::new(SyntaxKind::QualifiedName, children));
            } else {
                break;
            }
        }
        node
    }

    fn parse_simple_name(&mut self) -> SyntaxElement {
        if !self.at_ident_like() && !self.is_predefined_type_at(0) {
            if self.at_eof() {
                self.expected("expected identifier");
                return SyntaxElement::Node(SyntaxNode::new(SyntaxKind::Error, Vec::new()));
            }
            // The token takes the name's place, so it is stepped over (Roslyn's tree has a
            // missing identifier and makes the token skipped-tokens trivia).
            let mut children = Vec::new();
            self.skip_token("expected identifier", &mut children);
            return children.pop().expect("skip_token bumps a token");
        }
        let ident = SyntaxElement::Token(self.bump().unwrap());
        if self.at_text("<") {
            let mut children = vec![ident];
            children.push(SyntaxElement::Node(self.parse_type_argument_list()));
            SyntaxElement::Node(SyntaxNode::new(SyntaxKind::GenericName, children))
        } else {
            ident
        }
    }

    fn parse_type(&mut self) -> SyntaxElement {
        self.parse_type_ex(false)
    }

    fn parse_type_in_expr(&mut self) -> SyntaxElement {
        self.parse_type_ex(true)
    }

    fn parse_type_ex(&mut self, stop_at_ternary: bool) -> SyntaxElement {
        if self.too_deep() {
            if let Some(tok) = self.bump() {
                return SyntaxElement::Token(tok);
            }
            return SyntaxElement::Node(SyntaxNode::new(SyntaxKind::Error, Vec::new()));
        }
        self.depth += 1;
        let res = self.parse_type_inner(stop_at_ternary);
        self.depth -= 1;
        res
    }

    fn at_function_pointer_type(&self) -> bool {
        self.at_kw("delegate") && self.at_n_text(1, "*")
    }

    /// A function pointer type (C# 9): `delegate*<int, void>` or
    /// `delegate* unmanaged[Cdecl]<int, void>`.
    fn parse_function_pointer_type(&mut self) -> SyntaxElement {
        let mut children = Vec::new();
        self.bump_into(&mut children); // delegate
        self.bump_into(&mut children); // *
        if self.at_kw("managed") || self.at_kw("unmanaged") {
            self.bump_into(&mut children);
            if self.at(SyntaxKind::OpenBracket) {
                children.push(SyntaxElement::Node(self.parse_bracketed_argument_list()));
            }
        } else if self.at_bad_function_pointer_calling_convention(0) {
            // Roslyn takes an identifier followed by `[` or `<` as a misspelled
            // `unmanaged`/`managed` (`delegate*invalid[Cdecl]<int>`), which it leaves as
            // written: keep it in an error node.
            self.error("expected 'managed' or 'unmanaged'");
            let mut bad = Vec::new();
            self.bump_into(&mut bad);
            children.push(SyntaxElement::Node(SyntaxNode::new(SyntaxKind::Error, bad)));
            if self.at(SyntaxKind::OpenBracket) {
                children.push(SyntaxElement::Node(self.parse_bracketed_argument_list()));
            }
        }
        if self.at_text("<") {
            children.push(SyntaxElement::Node(self.parse_type_argument_list()));
        }
        SyntaxElement::Node(SyntaxNode::new(SyntaxKind::GenericName, children))
    }

    fn parse_type_inner(&mut self, stop_at_ternary: bool) -> SyntaxElement {
        // Function pointer type (C# 9): `delegate*<int, void>` or `delegate* unmanaged[Cdecl]<int, void>`
        let mut ty = if self.at_function_pointer_type() {
            self.parse_function_pointer_type()
        } else if self.at(SyntaxKind::OpenParen) {
            SyntaxElement::Node(self.parse_tuple_type())
        } else if self.is_predefined_type_at(0) {
            SyntaxElement::Token(self.bump().unwrap())
        } else {
            self.parse_name()
        };

        // Postfix type modifiers: `?`, `[]`, `[,]`, `*`
        loop {
            if self.at_text("?") && !(stop_at_ternary && self.question_starts_ternary(0)) {
                let mut children = vec![ty];
                self.bump_into(&mut children);
                ty = SyntaxElement::Node(SyntaxNode::new(SyntaxKind::NullableType, children));
            } else if self.looks_like_nullable_array_rank_specifier(0) {
                let mut children = vec![ty];
                self.bump_question_split_into(&mut children);
                ty = SyntaxElement::Node(SyntaxNode::new(SyntaxKind::NullableType, children));
            } else if self.at(SyntaxKind::OpenBracket) && self.looks_like_array_rank_specifier(0) {
                let mut children = vec![ty];
                self.bump_into(&mut children); // [
                while self.at(SyntaxKind::Comma) {
                    self.bump_into(&mut children);
                }
                self.expect_kind(SyntaxKind::CloseBracket, "expected ']'", &mut children);
                ty = SyntaxElement::Node(SyntaxNode::new(SyntaxKind::ArrayType, children));
            } else if self.at_text("*") {
                let mut children = vec![ty];
                self.bump_into(&mut children);
                ty = SyntaxElement::Node(SyntaxNode::new(SyntaxKind::TokenTree, children));
            } else {
                break;
            }
        }

        ty
    }

    fn looks_like_array_rank_specifier(&self, idx: usize) -> bool {
        if !self.at_n(idx, SyntaxKind::OpenBracket) {
            return false;
        }
        let mut i = idx + 1;
        while self.at_n(i, SyntaxKind::Comma) {
            i += 1;
        }
        self.at_n(i, SyntaxKind::CloseBracket)
    }

    fn looks_like_nullable_array_rank_specifier(&self, idx: usize) -> bool {
        if !self.at_n_text(idx, "?[") {
            return false;
        }
        let mut i = idx + 1;
        while self.at_n(i, SyntaxKind::Comma) {
            i += 1;
        }
        self.at_n(i, SyntaxKind::CloseBracket)
    }

    /// When `ty` is a tuple type with one element (`(T)`), reports the `,` and the element
    /// Roslyn's parser inserts as missing tokens before its `)`.
    fn report_one_element_tuple(&mut self, ty: &SyntaxElement) -> bool {
        let SyntaxElement::Node(node) = ty else {
            return false;
        };
        if node.kind() != SyntaxKind::TupleType {
            return false;
        }
        let has_comma = node
            .children()
            .iter()
            .any(|c| matches!(c, SyntaxElement::Token(t) if t.kind == SyntaxKind::Comma));
        let Some(close) = node.children().last().and_then(|c| match c {
            SyntaxElement::Token(t) if t.kind == SyntaxKind::CloseParen => Some(t.range),
            _ => None,
        }) else {
            return false;
        };
        // `(`, the element (and its name), `)`.
        if node.children().len() < 3 || has_comma {
            return false;
        }
        self.errors.push(SyntaxError {
            message: "expected ',' in tuple type".into(),
            range: close,
            recovery: Recovery::MissingToken,
        });
        true
    }

    fn parse_tuple_type(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_kind(SyntaxKind::OpenParen, "expected '('", &mut children);
        while !self.at_eof() && !self.at(SyntaxKind::CloseParen) {
            let before = self.steps;
            let elem_ty = self.parse_type();
            children.push(elem_ty);
            if self.at_ident_like() {
                self.bump_into(&mut children);
            }
            if self.at(SyntaxKind::Comma) {
                self.bump_into(&mut children);
            } else if !self.at(SyntaxKind::CloseParen) {
                if self.steps == before {
                    self.skip_token("unexpected token in tuple type", &mut children);
                } else {
                    break;
                }
            }
        }
        self.expect_kind(
            SyntaxKind::CloseParen,
            "expected ')' to close tuple type",
            &mut children,
        );
        SyntaxNode::new(SyntaxKind::TupleType, children)
    }

    fn parse_type_argument_list(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("<", "expected '<'", &mut children);
        while !self.at_eof() && !self.at_gt_split() {
            let before = self.steps;
            // Support unbound generic types like `Dictionary<,>`
            if self.at(SyntaxKind::Comma) {
                self.bump_into(&mut children);
                continue;
            }
            // Function pointer parameters: `delegate*<ref int, in T, out U, ref readonly V>`
            while self.at_kw("ref") || self.at_kw("in") || self.at_kw("out") || self.at_kw("readonly")
            {
                self.bump_into(&mut children);
            }
            let ty = self.parse_type();
            children.push(ty);
            if self.at(SyntaxKind::Comma) {
                self.bump_into(&mut children);
            } else if !self.at_gt_split() {
                if self.steps == before {
                    self.skip_token("unexpected token in type argument list", &mut children);
                } else {
                    break;
                }
            }
        }
        if !self.bump_gt_into(&mut children) {
            self.expected("expected '>' to close type argument list");
        }
        SyntaxNode::new(SyntaxKind::TypeArgumentList, children)
    }

    fn is_predefined_type_at(&self, idx: usize) -> bool {
        self.peek(idx).is_some_and(|t| {
            t.kind.is_keyword()
                && matches!(
                    t.text.as_str(),
                    "bool"
                        | "byte"
                        | "sbyte"
                        | "short"
                        | "ushort"
                        | "int"
                        | "uint"
                        | "long"
                        | "ulong"
                        | "float"
                        | "double"
                        | "decimal"
                        | "char"
                        | "string"
                        | "object"
                        | "void"
                        | "nint"
                        | "nuint"
                        | "dynamic"
                        | "var"
                )
        })
    }

    // -------------------------------------------------------------------------
    // Statements
    // -------------------------------------------------------------------------

    fn parse_block(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        let prev_when = self.in_switch_arm_when;
        self.in_switch_arm_when = false;
        let open_range = self.current_range();
        let opened = self.expect_kind(SyntaxKind::OpenBrace, "expected '{'", &mut children);

        if opened {
            if self.too_deep() {
                while !self.at_eof() && !self.at(SyntaxKind::CloseBrace) {
                    self.bump_into(&mut children);
                }
            } else {
                self.depth += 1;
                while !self.at_eof() && !self.at(SyntaxKind::CloseBrace) {
                    if self.ends_statement_list() {
                        break;
                    }
                    let before = self.steps;
                    children.push(SyntaxElement::Node(self.parse_statement()));
                    if self.steps == before {
                        self.skip_token("unexpected token in block", &mut children);
                    }
                }
                self.depth -= 1;
            }
        }

        if self.at(SyntaxKind::CloseBrace) {
            self.bump_into(&mut children);
        } else if opened && self.ends_statement_list() {
            self.expected("missing '}' before a member declaration");
        } else if opened && self.at_eof() {
            // Roslyn's `}` is a missing token at the end of the file: the block's `{` and
            // statements are formatted like any other.
            self.expected("unclosed '{' block: missing '}' at the end of the file");
        } else {
            self.errors.push(SyntaxError {
                message: "unclosed '{' block".to_string(),
                range: open_range,
                recovery: Recovery::None,
            });
        }
        self.in_switch_arm_when = prev_when;

        SyntaxNode::new(SyntaxKind::Block, children)
    }

    /// Roslyn's `ParseStatements` stops at a token that cannot start a statement when
    /// `IsTerminator` holds for it: one that can start a namespace member
    /// (`IsNamespaceMemberStartOrStop`, always on) or, in a member of a type, one that can
    /// start a member (`IsPossibleMemberStartOrStop`). The block then gets a missing `}` and
    /// the enclosing body reads the rest as members (`void M() {\n public int x;` ends `M`).
    /// Only keywords that never start a statement are listed (`static`, `extern`, `const`,
    /// `unsafe`, `readonly`, `new`, `delegate`... do).
    fn ends_statement_list(&self) -> bool {
        let Some(token) = self.peek(0) else {
            return false;
        };
        if !token.kind.is_keyword() {
            return false;
        }
        match token.text.as_str() {
            "public" | "private" | "protected" | "internal" | "abstract" | "sealed" | "class"
            | "struct" | "interface" | "enum" | "namespace" => true,
            "override" | "virtual" | "event" | "implicit" | "explicit" => self.in_type_member,
            _ => false,
        }
    }

    fn parse_statement(&mut self) -> SyntaxNode {
        if self.too_deep() {
            let mut children = Vec::new();
            self.bump_into(&mut children);
            return SyntaxNode::new(SyntaxKind::Error, children);
        }
        self.depth += 1;
        let stmt = self.parse_statement_inner();
        self.depth -= 1;
        stmt
    }

    fn parse_statement_inner(&mut self) -> SyntaxNode {
        match self.current() {
            SyntaxKind::OpenBrace => return self.parse_block(),
            SyntaxKind::Semicolon => return self.parse_empty_statement(),
            _ => {}
        }

        if self.at_kw("if") {
            return self.parse_if_statement();
        }
        if self.at_kw("switch") && self.at_n(1, SyntaxKind::OpenParen) {
            return self.parse_switch_statement();
        }
        if self.at_kw("for") {
            return self.parse_for_statement();
        }
        if self.at_kw("foreach") || (self.at_kw("await") && self.at_n_kw(1, "foreach")) {
            return self.parse_foreach_statement();
        }
        if self.at_kw("while") {
            return self.parse_while_statement();
        }
        if self.at_kw("do") {
            return self.parse_do_statement();
        }
        if self.at_kw("try") {
            return self.parse_try_statement();
        }
        if self.at_kw("using") || (self.at_kw("await") && self.at_n_kw(1, "using")) {
            return self.parse_using_statement();
        }
        if self.at_kw("lock") {
            return self.parse_lock_statement();
        }
        if self.at_kw("fixed") {
            return self.parse_fixed_statement();
        }
        if (self.at_kw("checked") || self.at_kw("unchecked"))
            && self.at_n(1, SyntaxKind::OpenBrace)
        {
            return self.parse_checked_statement();
        }
        if self.at_kw("unsafe") && self.at_n(1, SyntaxKind::OpenBrace) {
            return self.parse_unsafe_statement();
        }
        if self.at_kw("return") {
            return self.parse_return_statement();
        }
        if self.at_kw("throw") {
            return self.parse_throw_statement();
        }
        if self.at_kw("yield") && (self.at_n_kw(1, "return") || self.at_n_kw(1, "break")) {
            return self.parse_yield_statement();
        }
        if self.at_kw("break") {
            return self.parse_break_statement();
        }
        if self.at_kw("continue") {
            return self.parse_continue_statement();
        }
        if self.at_kw("goto") {
            return self.parse_goto_statement();
        }
        if self.at_ident_like() && self.at_n(1, SyntaxKind::Colon) {
            return self.parse_labeled_statement();
        }
        if self.looks_like_local_function() {
            return self.parse_local_function_statement();
        }
        if self.at(SyntaxKind::OpenBracket) && self.statement_brackets_are_attributes() {
            let mut children = Vec::new();
            self.parse_attribute_lists(&mut children);
            if self.at_member_modifier_of_attributed_local() {
                return self.parse_attributed_local_with_member_modifiers(children);
            }
            let stmt = self.parse_statement_inner();
            let kind = stmt.kind();
            children.extend(stmt.into_children());
            return SyntaxNode::new(kind, children);
        }
        if self.looks_like_local_declaration() {
            return self.parse_local_declaration_statement();
        }
        if self.token_starts_else_or_elif_branch(0) && !self.can_start_expression() {
            return self.consume_preprocessor_alt_branch_node();
        }

        self.parse_expression_statement()
    }

    /// After a statement's attribute lists: whether its modifiers (Roslyn's
    /// `ParseLocalDeclarationStatementModifiers`: `IsDeclarationModifier` or
    /// `IsAdditionalLocalFunctionModifier`) include one that only a member may take, an
    /// accessibility modifier or `volatile`. Roslyn still reads a local declaration or
    /// function: it only backs out of the statement list at such a modifier without
    /// attributes (a member after a missing `}`).
    fn at_member_modifier_of_attributed_local(&self) -> bool {
        let mut idx = 0;
        let mut member_only = false;
        while let Some(t) = self.peek(idx).filter(|t| t.kind.is_keyword()) {
            match t.text.as_str() {
                "public" | "internal" | "protected" | "private" | "volatile" => member_only = true,
                "const" | "static" | "readonly" | "unsafe" | "extern" => {}
                _ => break,
            }
            idx += 1;
        }
        member_only
    }

    /// `[A] internal int x = 1;`, `[A] public void F() { }`, and `[A] internal` before a
    /// token that cannot start a type (a local declaration whose type, name and `;` are
    /// missing, as Roslyn's `ParseLocalDeclaration` makes it).
    fn parse_attributed_local_with_member_modifiers(
        &mut self,
        mut children: Vec<SyntaxElement>,
    ) -> SyntaxNode {
        while self.peek(0).is_some_and(|t| {
            t.kind.is_keyword()
                && matches!(
                    t.text.as_str(),
                    "public"
                        | "internal"
                        | "protected"
                        | "private"
                        | "volatile"
                        | "const"
                        | "readonly"
                        | "unsafe"
                        | "extern"
                )
                // (`static` and `async` are read by the local function parse below.)
        }) {
            self.bump_into(&mut children);
        }
        if self.looks_like_local_function() {
            let stmt = self.parse_local_function_statement();
            children.extend(stmt.into_children());
            return SyntaxNode::new(SyntaxKind::LocalFunctionStatement, children);
        }
        if self.at_kw("static") {
            self.bump_into(&mut children);
        }
        if self.scan_type_lookahead(0).is_none() {
            self.expected("expected type");
            self.expected("expected ';' after local declaration");
            return SyntaxNode::new(SyntaxKind::LocalDeclarationStatement, children);
        }
        self.parse_local_declaration_body(&mut children);
        self.expect_kind(
            SyntaxKind::Semicolon,
            "expected ';' after local declaration",
            &mut children,
        );
        SyntaxNode::new(SyntaxKind::LocalDeclarationStatement, children)
    }

    fn parse_empty_statement(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_kind(SyntaxKind::Semicolon, "expected ';'", &mut children);
        SyntaxNode::new(SyntaxKind::EmptyStatement, children)
    }

    fn parse_if_statement(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("if", "expected 'if'", &mut children);
        self.parse_parenthesized_condition(&mut children);
        children.push(SyntaxElement::Node(self.parse_statement()));
        if self.at_kw("else") {
            children.push(SyntaxElement::Node(self.parse_else_clause()));
        }
        SyntaxNode::new(SyntaxKind::IfStatement, children)
    }

    fn parse_else_clause(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("else", "expected 'else'", &mut children);
        children.push(SyntaxElement::Node(self.parse_statement()));
        SyntaxNode::new(SyntaxKind::ElseClause, children)
    }

    fn parse_parenthesized_condition(&mut self, children: &mut Vec<SyntaxElement>) {
        self.expect_kind(SyntaxKind::OpenParen, "expected '('", children);
        if !self.at(SyntaxKind::CloseParen) && !self.at_eof() {
            let expr = self.parse_expression();
            children.push(expr);
        }
        if !self.at(SyntaxKind::CloseParen) && self.token_starts_else_or_elif_branch(0) {
            self.consume_preprocessor_alt_branch(children);
        }
        self.expect_kind(SyntaxKind::CloseParen, "expected ')'", children);
    }

    fn parse_switch_statement(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("switch", "expected 'switch'", &mut children);
        if self.paren_group_has_top_level_comma() {
            // `switch (a, b) { ... }` switches on a tuple literal; like Roslyn, the
            // parentheses belong to the tuple (there are no separate condition parens).
            children.push(self.parse_expression());
        } else {
            self.parse_parenthesized_condition(&mut children);
        }
        if self.expect_kind(
            SyntaxKind::OpenBrace,
            "expected '{' in switch statement",
            &mut children,
        ) {
            while !self.at_eof() && !self.at(SyntaxKind::CloseBrace) {
                let before = self.steps;
                if self.at_kw("case") || self.at_kw("default") {
                    children.push(SyntaxElement::Node(self.parse_switch_section()));
                } else if self.ends_statement_list() {
                    break;
                } else {
                    self.expected("expected 'case' or 'default' in switch statement");
                    self.bump_into(&mut children);
                }
                if self.steps == before {
                    self.bump_into(&mut children);
                }
            }
            self.expect_kind(
                SyntaxKind::CloseBrace,
                "expected '}' to close switch statement",
                &mut children,
            );
        }
        SyntaxNode::new(SyntaxKind::SwitchStatement, children)
    }

    /// Whether the current `(` group contains a comma at its own nesting level.
    fn paren_group_has_top_level_comma(&self) -> bool {
        if !self.at(SyntaxKind::OpenParen) {
            return false;
        }
        let mut depth = 0usize;
        let mut n = 0usize;
        while let Some(tok) = self.peek(n) {
            match tok.kind {
                SyntaxKind::OpenParen | SyntaxKind::OpenBracket | SyntaxKind::OpenBrace => {
                    depth += 1;
                }
                SyntaxKind::CloseParen | SyntaxKind::CloseBracket | SyntaxKind::CloseBrace => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return false;
                    }
                }
                SyntaxKind::Comma if depth == 1 => return true,
                SyntaxKind::Semicolon | SyntaxKind::Eof => return false,
                _ => {}
            }
            n += 1;
        }
        false
    }

    fn parse_switch_section(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        while self.at_kw("case") || self.at_kw("default") {
            children.push(SyntaxElement::Node(self.parse_switch_label()));
        }
        while !self.at_eof()
            && !self.at(SyntaxKind::CloseBrace)
            && !self.at_kw("case")
            && !self.at_kw("default")
            && !self.ends_statement_list()
        {
            let before = self.steps;
            children.push(SyntaxElement::Node(self.parse_statement()));
            if self.steps == before {
                self.skip_token("unexpected token in switch section", &mut children);
            }
        }
        SyntaxNode::new(SyntaxKind::SwitchSection, children)
    }

    fn parse_switch_label(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        if self.at_kw("case") {
            self.bump_into(&mut children);
            self.parse_nested_pattern(&mut children);
            if self.at_kw("when") {
                self.bump_into(&mut children);
                let cond = self.parse_expression();
                children.push(cond);
            }
        } else {
            self.expect_text("default", "expected 'default'", &mut children);
        }
        self.expect_kind(SyntaxKind::Colon, "expected ':' after switch label", &mut children);
        SyntaxNode::new(SyntaxKind::SwitchLabel, children)
    }

    fn parse_for_statement(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("for", "expected 'for'", &mut children);
        self.expect_kind(SyntaxKind::OpenParen, "expected '('", &mut children);

        // Initializer
        if !self.at(SyntaxKind::Semicolon) && !self.at(SyntaxKind::CloseParen) && !self.at_eof() {
            if self.looks_like_local_declaration() {
                self.parse_local_declaration_body(&mut children);
            } else {
                self.parse_comma_separated_expressions(&mut children, SyntaxKind::Semicolon);
            }
        }
        self.expect_kind(SyntaxKind::Semicolon, "expected ';' in for header", &mut children);

        // Condition
        if !self.at(SyntaxKind::Semicolon) && !self.at(SyntaxKind::CloseParen) && !self.at_eof() {
            let cond = self.parse_expression();
            children.push(cond);
        }
        self.expect_kind(SyntaxKind::Semicolon, "expected ';' in for header", &mut children);

        // Incrementors
        if !self.at(SyntaxKind::CloseParen) && !self.at_eof() {
            self.parse_comma_separated_expressions(&mut children, SyntaxKind::CloseParen);
        }
        self.expect_kind(SyntaxKind::CloseParen, "expected ')'", &mut children);
        children.push(SyntaxElement::Node(self.parse_statement()));
        SyntaxNode::new(SyntaxKind::ForStatement, children)
    }

    fn parse_comma_separated_expressions(
        &mut self,
        children: &mut Vec<SyntaxElement>,
        stop: SyntaxKind,
    ) {
        while !self.at_eof() && !self.at(stop) {
            let before = self.steps;
            let expr = self.parse_expression();
            children.push(expr);
            if self.at(SyntaxKind::Comma) {
                self.bump_into(children);
            } else {
                if self.steps == before {
                    self.bump_into(children);
                }
                break;
            }
        }
    }

    /// `(int a, var (b, c))`: no tuple type has `var (` in it.
    fn at_nested_var_deconstruction(&self) -> bool {
        let mut depth = 0;
        for n in 0.. {
            if self.at_n(n, SyntaxKind::OpenParen) {
                if n > 0 && self.peek(n - 1).is_some_and(|t| t.text == "var") {
                    return true;
                }
                depth += 1;
            } else if self.at_n(n, SyntaxKind::CloseParen) {
                depth -= 1;
            } else if self.peek(n).is_none() || self.at_n(n, SyntaxKind::Semicolon) {
                return false;
            }
            if depth == 0 {
                return false;
            }
        }
        false
    }

    fn parse_foreach_statement(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        if self.at_kw("await") {
            self.bump_into(&mut children);
        }
        self.expect_text("foreach", "expected 'foreach'", &mut children);
        self.expect_kind(SyntaxKind::OpenParen, "expected '('", &mut children);
        if self.at_kw("ref") {
            self.bump_into(&mut children);
            if self.at_kw("readonly") {
                self.bump_into(&mut children);
            }
        }
        // `foreach (var (a, b) in items)` or `foreach ((int a, int b) in items)` or `foreach (var x in items)`
        if self.at_kw("var") && self.at_n(1, SyntaxKind::OpenParen) {
            self.bump_into(&mut children);
            children.push(SyntaxElement::Node(self.parse_tuple_or_paren_expr()));
        } else if self.at_nested_var_deconstruction() {
            children.push(SyntaxElement::Node(self.parse_tuple_or_paren_expr()));
        } else if !self.at_kw("in") && !self.at(SyntaxKind::CloseParen) && !self.at_eof() {
            let ty = self.parse_type();
            children.push(ty);
            if self.at_ident_like() && !self.at_kw("in") {
                self.bump_into(&mut children);
            }
        }
        self.expect_text("in", "expected 'in' in foreach", &mut children);
        if !self.at(SyntaxKind::CloseParen) && !self.at_eof() {
            let expr = self.parse_expression();
            children.push(expr);
        }
        self.expect_kind(SyntaxKind::CloseParen, "expected ')'", &mut children);
        children.push(SyntaxElement::Node(self.parse_statement()));
        SyntaxNode::new(SyntaxKind::ForEachStatement, children)
    }

    fn parse_while_statement(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("while", "expected 'while'", &mut children);
        self.parse_parenthesized_condition(&mut children);
        children.push(SyntaxElement::Node(self.parse_statement()));
        SyntaxNode::new(SyntaxKind::WhileStatement, children)
    }

    fn parse_do_statement(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("do", "expected 'do'", &mut children);
        children.push(SyntaxElement::Node(self.parse_statement()));
        self.expect_text("while", "expected 'while' after do body", &mut children);
        self.parse_parenthesized_condition(&mut children);
        self.expect_kind(SyntaxKind::Semicolon, "expected ';' after do-while", &mut children);
        SyntaxNode::new(SyntaxKind::DoStatement, children)
    }

    fn parse_try_statement(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("try", "expected 'try'", &mut children);
        children.push(SyntaxElement::Node(self.parse_block()));
        while self.at_kw("catch") {
            children.push(SyntaxElement::Node(self.parse_catch_clause()));
        }
        if self.at_kw("finally") {
            children.push(SyntaxElement::Node(self.parse_finally_clause()));
        }
        SyntaxNode::new(SyntaxKind::TryStatement, children)
    }

    fn parse_catch_clause(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("catch", "expected 'catch'", &mut children);
        if self.at(SyntaxKind::OpenParen) {
            self.bump_into(&mut children);
            if !self.at(SyntaxKind::CloseParen) && !self.at_eof() {
                let ty = self.parse_type();
                children.push(ty);
                if self.at_ident_like() {
                    self.bump_into(&mut children);
                }
            }
            self.expect_kind(SyntaxKind::CloseParen, "expected ')'", &mut children);
        }
        if self.at_kw("when") {
            self.bump_into(&mut children);
            self.parse_parenthesized_condition(&mut children);
        }
        children.push(SyntaxElement::Node(self.parse_block()));
        SyntaxNode::new(SyntaxKind::CatchClause, children)
    }

    fn parse_finally_clause(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("finally", "expected 'finally'", &mut children);
        children.push(SyntaxElement::Node(self.parse_block()));
        SyntaxNode::new(SyntaxKind::FinallyClause, children)
    }

    fn parse_using_statement(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        if self.at_kw("await") {
            self.bump_into(&mut children);
        }
        self.expect_text("using", "expected 'using'", &mut children);
        if self.at(SyntaxKind::OpenParen) {
            self.bump_into(&mut children);
            if !self.at(SyntaxKind::CloseParen) && !self.at_eof() {
                if self.looks_like_local_declaration() {
                    self.parse_local_declaration_body(&mut children);
                } else {
                    let expr = self.parse_expression();
                    children.push(expr);
                }
            }
            self.expect_kind(SyntaxKind::CloseParen, "expected ')'", &mut children);
            children.push(SyntaxElement::Node(self.parse_statement()));
        } else {
            // C# 8 using declaration: `using var stream = File.OpenRead(path);`
            self.parse_local_declaration_body(&mut children);
            self.expect_kind(SyntaxKind::Semicolon, "expected ';' after using declaration", &mut children);
        }
        SyntaxNode::new(SyntaxKind::UsingStatement, children)
    }

    fn parse_lock_statement(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("lock", "expected 'lock'", &mut children);
        self.parse_parenthesized_condition(&mut children);
        children.push(SyntaxElement::Node(self.parse_statement()));
        SyntaxNode::new(SyntaxKind::LockStatement, children)
    }

    fn parse_fixed_statement(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("fixed", "expected 'fixed'", &mut children);
        self.expect_kind(SyntaxKind::OpenParen, "expected '('", &mut children);
        if !self.at(SyntaxKind::CloseParen) && !self.at_eof() {
            self.parse_local_declaration_body(&mut children);
        }
        self.expect_kind(SyntaxKind::CloseParen, "expected ')'", &mut children);
        children.push(SyntaxElement::Node(self.parse_statement()));
        SyntaxNode::new(SyntaxKind::FixedStatement, children)
    }

    fn parse_checked_statement(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.bump_into(&mut children); // checked / unchecked
        children.push(SyntaxElement::Node(self.parse_block()));
        SyntaxNode::new(SyntaxKind::CheckedStatement, children)
    }

    fn parse_unsafe_statement(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("unsafe", "expected 'unsafe'", &mut children);
        children.push(SyntaxElement::Node(self.parse_block()));
        SyntaxNode::new(SyntaxKind::UnsafeStatement, children)
    }

    fn parse_return_statement(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("return", "expected 'return'", &mut children);
        if !self.at(SyntaxKind::Semicolon) && !self.at_eof() {
            let expr = self.parse_expression();
            children.push(expr);
        }
        self.expect_kind(SyntaxKind::Semicolon, "expected ';' after return", &mut children);
        SyntaxNode::new(SyntaxKind::ReturnStatement, children)
    }

    fn parse_throw_statement(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("throw", "expected 'throw'", &mut children);
        if !self.at(SyntaxKind::Semicolon) && !self.at_eof() {
            let expr = self.parse_expression();
            children.push(expr);
        }
        self.expect_kind(SyntaxKind::Semicolon, "expected ';' after throw", &mut children);
        SyntaxNode::new(SyntaxKind::ThrowStatement, children)
    }

    fn parse_yield_statement(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("yield", "expected 'yield'", &mut children);
        if self.at_kw("return") {
            self.bump_into(&mut children);
            if !self.at(SyntaxKind::Semicolon) && !self.at_eof() {
                let expr = self.parse_expression();
                children.push(expr);
            }
        } else {
            self.expect_text("break", "expected 'return' or 'break' after 'yield'", &mut children);
        }
        self.expect_kind(SyntaxKind::Semicolon, "expected ';' after yield", &mut children);
        SyntaxNode::new(SyntaxKind::YieldStatement, children)
    }

    fn parse_break_statement(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("break", "expected 'break'", &mut children);
        // C# 15 `break label;`
        if self.at_ident_like() {
            self.bump_into(&mut children);
        }
        self.expect_kind(SyntaxKind::Semicolon, "expected ';' after break", &mut children);
        SyntaxNode::new(SyntaxKind::BreakStatement, children)
    }

    fn parse_continue_statement(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("continue", "expected 'continue'", &mut children);
        // C# 15 `continue label;`
        if self.at_ident_like() {
            self.bump_into(&mut children);
        }
        self.expect_kind(SyntaxKind::Semicolon, "expected ';' after continue", &mut children);
        SyntaxNode::new(SyntaxKind::ContinueStatement, children)
    }

    fn parse_goto_statement(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("goto", "expected 'goto'", &mut children);
        if self.at_kw("case") {
            self.bump_into(&mut children);
            let expr = self.parse_expression();
            children.push(expr);
        } else if self.at_kw("default") || self.at_ident_like() {
            self.bump_into(&mut children);
        }
        self.expect_kind(SyntaxKind::Semicolon, "expected ';' after goto", &mut children);
        SyntaxNode::new(SyntaxKind::GotoStatement, children)
    }

    fn parse_labeled_statement(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.bump_into(&mut children); // label ident
        self.bump_into(&mut children); // :
        if !self.at(SyntaxKind::CloseBrace) && !self.at_eof() {
            children.push(SyntaxElement::Node(self.parse_statement()));
        }
        SyntaxNode::new(SyntaxKind::LabeledStatement, children)
    }

    fn parse_local_function_statement(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.parse_attribute_lists(&mut children);
        while self.is_local_function_modifier_at(0) {
            self.bump_into(&mut children);
        }
        let ret_ty = self.parse_type();
        children.push(ret_ty);
        if self.at_ident_like() {
            self.bump_into(&mut children);
        }
        if self.at_text("<") {
            children.push(SyntaxElement::Node(self.parse_type_parameter_list()));
        }
        if self.at(SyntaxKind::OpenParen) {
            children.push(SyntaxElement::Node(self.parse_parameter_list()));
        }
        while self.at_kw("where") {
            children.push(SyntaxElement::Node(
                self.parse_type_parameter_constraint_clause(),
            ));
        }
        self.parse_method_or_accessor_body(&mut children, false);
        SyntaxNode::new(SyntaxKind::LocalFunctionStatement, children)
    }

    fn parse_local_declaration_statement(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.parse_local_declaration_body(&mut children);
        self.expect_kind(
            SyntaxKind::Semicolon,
            "expected ';' after local declaration",
            &mut children,
        );
        SyntaxNode::new(SyntaxKind::LocalDeclarationStatement, children)
    }

    fn parse_local_declaration_body(&mut self, children: &mut Vec<SyntaxElement>) {
        while self.peek(0).is_some_and(|t| {
            t.kind.is_keyword()
                && matches!(
                    t.text.as_str(),
                    "const" | "ref" | "readonly" | "scoped" | "static" | "volatile"
                )
        }) {
            self.bump_into(children);
        }
        let ty = self.parse_type();
        let type_ends_line = match &ty {
            SyntaxElement::Token(t) => Some(t),
            SyntaxElement::Node(n) => n.last_token(),
        }
        .is_some_and(|t| t.has_trailing_newline());
        children.push(ty);
        if type_ends_line && self.name_starts_next_statement() {
            self.expected("expected identifier");
            return;
        }

        loop {
            if self.at_ident_like() {
                self.bump_into(children);
            } else {
                break;
            }
            if self.at_text("=") {
                self.bump_into(children);
                let init = self.parse_variable_initializer();
                children.push(init);
            }
            if self.at(SyntaxKind::Comma) {
                self.bump_into(children);
            } else {
                break;
            }
        }
    }

    /// After the type of a declaration that ends its line: whether the name on the next line
    /// starts the next statement (Roslyn's `ParseVariableDeclarator`, for `int` then
    /// `Console.WriteLine();`): a `.`, `(`, `->` or binary operator other than `=` follows
    /// it, and a `(` or `<` does not open the parameters of a local function (followed by
    /// `{`, `=>` or `where`: `IsLocalFunctionAfterIdentifier`). The declaration then has a
    /// missing name and `;`.
    fn name_starts_next_statement(&self) -> bool {
        if !self.at_n(0, SyntaxKind::Identifier) {
            return false;
        }
        let Some(next) = self.peek(1) else {
            return false;
        };
        let starts = next.kind == SyntaxKind::Dot
            || next.kind == SyntaxKind::OpenParen
            || (next.kind == SyntaxKind::Keyword && matches!(next.text.as_str(), "is" | "as"))
            || (next.kind == SyntaxKind::Operator
                && matches!(
                    next.text.as_str(),
                    "." | "->"
                        | "??"
                        | "||"
                        | "&&"
                        | "|"
                        | "^"
                        | "&"
                        | "=="
                        | "!="
                        | "<"
                        | "<="
                        | ">"
                        | ">="
                        | "<<"
                        | ">>"
                        | ">>>"
                        | "+"
                        | "-"
                        | "*"
                        | "/"
                        | "%"
                ));
        if !starts {
            return false;
        }
        if next.kind == SyntaxKind::OpenParen || next.text == "<" {
            let mut idx = 1;
            if next.text == "<" {
                let Some(after) = self.scan_angle_brackets(idx) else {
                    return true;
                };
                idx = after;
            }
            let Some(after_params) =
                self.scan_balanced_delim(idx, SyntaxKind::OpenParen, SyntaxKind::CloseParen)
            else {
                return true;
            };
            let local_function = self.at_n(after_params, SyntaxKind::OpenBrace)
                || self.at_n_text(after_params, "=>")
                || self.at_n_text(after_params, "where");
            return !local_function;
        }
        true
    }

    fn parse_expression_statement(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        let before = self.steps;
        let expr = self.parse_expression();
        children.push(expr);
        if self.steps == before && self.at(SyntaxKind::CloseBrace) {
            // An embedded statement missing before `}` (`if (x) }`): like Roslyn, an expression
            // statement of missing tokens, leaving the `}` to the enclosing block.
            self.expected("expected ';' after expression");
        } else if self.steps == before && !self.at_eof() {
            self.skip_token("unexpected token in statement", &mut children);
        } else {
            self.expect_kind(
                SyntaxKind::Semicolon,
                "expected ';' after expression",
                &mut children,
            );
        }
        SyntaxNode::new(SyntaxKind::ExpressionStatement, children)
    }

    // -------------------------------------------------------------------------
    // Statement lookahead predicates (zero-allocation, read-only)
    // -------------------------------------------------------------------------

    fn is_local_function_modifier_at(&self, idx: usize) -> bool {
        self.peek(idx).is_some_and(|t| {
            t.kind.is_keyword()
                && matches!(
                    t.text.as_str(),
                    "static" | "async" | "unsafe" | "extern" | "ref" | "readonly"
                )
        })
    }

    fn looks_like_local_function(&self) -> bool {
        let mut idx = self.skip_attributes_lookahead(0);
        let had_attrs = idx > 0;
        let mut had_mod = false;
        let mut has_extern = false;
        while self.is_local_function_modifier_at(idx) {
            if self.at_n_kw(idx, "extern") {
                has_extern = true;
            }
            idx += 1;
            had_mod = true;
        }
        // `async (...) => ...` or `static (...) => ...` is a lambda, not a local function
        let Some(after_ty) = self.scan_type_lookahead(idx) else {
            return false;
        };
        if !self.at_n_ident_like(after_ty) {
            return false;
        }
        let mut cursor = after_ty + 1;
        if self.at_n_text(cursor, "<") {
            let Some(after_gen) = self.scan_angle_brackets(cursor) else {
                return false;
            };
            cursor = after_gen;
        }
        if !self.at_n(cursor, SyntaxKind::OpenParen) {
            return false;
        }
        let Some(after_paren) = self.scan_balanced_delim(cursor, SyntaxKind::OpenParen, SyntaxKind::CloseParen) else {
            return false;
        };
        let _ = (had_attrs, had_mod);
        self.at_n(after_paren, SyntaxKind::OpenBrace)
            || self.at_n_text(after_paren, "=>")
            || self.at_n_kw(after_paren, "where")
            || (has_extern && self.at_n(after_paren, SyntaxKind::Semicolon))
    }

    fn looks_like_local_declaration(&self) -> bool {
        let mut idx = 0;
        // Roslyn's `IsPossibleLocalDeclarationStatement`: a declaration modifier
        // (`IsDeclarationModifier`) starts a local declaration (`static readonly int y;`).
        if self.at_n_kw(idx, "const") || self.at_n_kw(idx, "static") || self.at_n_kw(idx, "volatile") {
            return true;
        }
        while self.peek(idx).is_some_and(|t| {
            t.kind.is_keyword() && matches!(t.text.as_str(), "ref" | "readonly" | "scoped")
        }) {
            idx += 1;
        }
        // `var x = ...` (but NOT `var (a, b) = ...`, which is parsed as deconstruction expr)
        if self.at_n_kw(idx, "var") {
            return self.at_n_ident_like(idx + 1)
                && (self.at_n_text(idx + 2, "=")
                    || self.at_n(idx + 2, SyntaxKind::Semicolon)
                    || self.at_n(idx + 2, SyntaxKind::Comma));
        }
        let Some(after_ty) = self.scan_type_lookahead(idx) else {
            return false;
        };
        if !self.at_n_ident_like(after_ty) {
            return false;
        }
        let after_name = after_ty + 1;
        self.at_n_text(after_name, "=")
            || self.at_n(after_name, SyntaxKind::Semicolon)
            || self.at_n(after_name, SyntaxKind::Comma)
            // Roslyn (`IsPossibleLocalDeclarationStatement`) takes a statement starting with a
            // predefined type not followed by `.` or `(` for a declaration whatever follows
            // the name: `int a b c;` is `int a` (missing `;`) then `b c;`.
            || (self.is_predefined_type_at(idx)
                && !self.at_n(idx + 1, SyntaxKind::Dot)
                && !self.at_n(idx + 1, SyntaxKind::OpenParen))
    }

    /// At a `[` that starts a statement: whether the brackets are attribute lists rather than
    /// a collection expression (Roslyn's `ParseStatementAttributeDeclarations`). After the
    /// first `[...]` and any `[...]` that follow it, a token that continues an expression
    /// (`.`, `?`, `!`, `++`, `--`, `->`, a binary or assignment operator, `switch {`,
    /// `with {`) makes them a collection expression. So does a `(` after more than one
    /// `[...]`, unless a type and an identifier follow it (`[A][B] (int, int) F()`).
    fn statement_brackets_are_attributes(&self) -> bool {
        let Some(mut idx) = self.scan_bracket_delim(0) else {
            return false;
        };
        let mut had_bracket_argument_list = false;
        while self.at_n(idx, SyntaxKind::OpenBracket) {
            let Some(after) = self.scan_bracket_delim(idx) else {
                return false;
            };
            idx = after;
            had_bracket_argument_list = true;
        }
        let Some(next) = self.peek(idx) else {
            return false;
        };
        let continues_expression = match next.kind {
            SyntaxKind::Dot => true,
            SyntaxKind::Keyword if matches!(next.text.as_str(), "is" | "as") => true,
            SyntaxKind::Operator => matches!(
                next.text.as_str(),
                "." | ".."
                    | "?"
                    | "?."
                    | "?["
                    | "!"
                    | "++"
                    | "--"
                    | "->"
                    | "??"
                    | "||"
                    | "&&"
                    | "|"
                    | "^"
                    | "&"
                    | "=="
                    | "!="
                    | "<"
                    | "<="
                    | ">"
                    | ">="
                    | "<<"
                    | ">>"
                    | ">>>"
                    | "+"
                    | "-"
                    | "*"
                    | "/"
                    | "%"
                    | "="
                    | "+="
                    | "-="
                    | "*="
                    | "/="
                    | "%="
                    | "&="
                    | "|="
                    | "^="
                    | "<<="
                    | ">>="
                    | ">>>="
                    | "??="
            ),
            _ => {
                matches!(next.text.as_str(), "switch" | "with")
                    && self.at_n(idx + 1, SyntaxKind::OpenBrace)
            }
        };
        if continues_expression {
            return false;
        }
        if had_bracket_argument_list && next.kind == SyntaxKind::OpenParen {
            return self
                .scan_type_lookahead(idx)
                .is_some_and(|after| self.at_n_ident_like(after));
        }
        true
    }

    fn skip_attributes_lookahead(&self, mut idx: usize) -> usize {
        while self.at_n(idx, SyntaxKind::OpenBracket) {
            let Some(after) =
                self.scan_balanced_delim(idx, SyntaxKind::OpenBracket, SyntaxKind::CloseBracket)
            else {
                break;
            };
            idx = after;
        }
        idx
    }

    fn scan_balanced_delim(
        &self,
        start: usize,
        open: SyntaxKind,
        close: SyntaxKind,
    ) -> Option<usize> {
        if !self.at_n(start, open) {
            return None;
        }
        let mut depth = 0usize;
        let mut i = start;
        while let Some(tok) = self.peek(i) {
            if tok.kind == SyntaxKind::Eof {
                return None;
            }
            if tok.kind == open {
                depth += 1;
            } else if tok.kind == close {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            i += 1;
        }
        None
    }

    fn scan_angle_brackets(&self, start: usize) -> Option<usize> {
        if !self.at_n_text(start, "<") {
            return None;
        }
        let mut depth: usize = 0;
        let mut i = start;
        while let Some(tok) = self.peek(i) {
            if tok.kind == SyntaxKind::Eof {
                return None;
            }
            match tok.text.as_str() {
                "<" => depth += 1,
                ">" => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Some(i + 1);
                    }
                }
                ">>" => {
                    if depth <= 2 {
                        return Some(i + 1);
                    }
                    depth -= 2;
                }
                ">>>" => {
                    if depth <= 3 {
                        return Some(i + 1);
                    }
                    depth -= 3;
                }
                "(" => {
                    // Only a tuple type can open a parenthesis inside type arguments, and it
                    // starts an argument: `a < b.F().Length, c > (d)` has no type arguments.
                    if !self
                        .peek(i.wrapping_sub(1))
                        .is_some_and(|t| matches!(t.text.as_str(), "<" | "," | "("))
                    {
                        return None;
                    }
                    i = self.scan_balanced_delim(i, SyntaxKind::OpenParen, SyntaxKind::CloseParen)?;
                    continue;
                }
                "[" | "?[" => {
                    i = self.scan_bracket_delim(i)?;
                    continue;
                }
                // Tokens that cannot appear inside a type parameter/argument list (a closing
                // `)`/`]` here is unbalanced: `F((a < b), a > c)` has no type arguments)
                ";" | "{" | "}" | ")" | "]" | "&&" | "||" | "==" | "!=" | "=" | "+=" | "-="
                | "=>" => {
                    return None;
                }
                _ => {}
            }
            i += 1;
        }
        None
    }

    fn scan_qualified_name(&self, start: usize) -> Option<usize> {
        let mut i = start;
        if !self.at_n_ident_like(i) {
            return None;
        }
        i += 1;
        loop {
            if self.at_n_text(i, "<") {
                i = self.scan_angle_brackets(i)?;
            }
            if self.at_n(i, SyntaxKind::Dot) || self.at_n_text(i, "::") {
                i += 1;
                if !self.at_n_ident_like(i) {
                    return None;
                }
                i += 1;
            } else {
                break;
            }
        }
        Some(i)
    }

    fn scan_bracket_delim(&self, start: usize) -> Option<usize> {
        if !self.at_n(start, SyntaxKind::OpenBracket) && !self.at_n_text(start, "?[") {
            return None;
        }
        let mut depth = 0usize;
        let mut i = start;
        while let Some(tok) = self.peek(i) {
            if tok.kind == SyntaxKind::Eof {
                return None;
            }
            if tok.kind == SyntaxKind::OpenBracket || tok.text == "?[" {
                depth += 1;
            } else if tok.kind == SyntaxKind::CloseBracket {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            i += 1;
        }
        None
    }

    fn scan_type_lookahead(&self, start: usize) -> Option<usize> {
        self.scan_type_lookahead_ex(start, false)
    }

    /// After `delegate*`, an identifier other than `managed`/`unmanaged` that is followed by
    /// `[` or `<`: Roslyn's parser reads it as a misspelled calling convention.
    fn at_bad_function_pointer_calling_convention(&self, idx: usize) -> bool {
        self.peek(idx).is_some_and(|t| t.kind == SyntaxKind::Identifier)
            && (self.at_n(idx + 1, SyntaxKind::OpenBracket) || self.at_n_text(idx + 1, "<"))
    }

    fn scan_type_lookahead_ex(&self, start: usize, stop_at_ternary: bool) -> Option<usize> {
        let mut i = start;
        if self.at_n_kw(i, "delegate") && self.at_n_text(i + 1, "*") {
            i += 2;
            if self.at_n_kw(i, "managed")
                || self.at_n_kw(i, "unmanaged")
                || self.at_bad_function_pointer_calling_convention(i)
            {
                i += 1;
                if self.at_n(i, SyntaxKind::OpenBracket) {
                    i = self.scan_balanced_delim(
                        i,
                        SyntaxKind::OpenBracket,
                        SyntaxKind::CloseBracket,
                    )?;
                }
            }
            if self.at_n_text(i, "<") {
                i = self.scan_angle_brackets(i)?;
            }
        } else if self.at_n(i, SyntaxKind::OpenParen) {
            // Tuple type: must contain at least one comma at top level inside `(...)`
            let end = self.scan_balanced_delim(i, SyntaxKind::OpenParen, SyntaxKind::CloseParen)?;
            if !self.paren_range_looks_like_tuple_type(i, end) {
                return None;
            }
            i = end;
        } else if self.is_predefined_type_at(i) {
            i += 1;
        } else {
            i = self.scan_qualified_name(i)?;
        }

        // Suffixes: `?`, `[]`, `[,]`, `*`
        loop {
            if (self.at_n_text(i, "?") && !(stop_at_ternary && self.question_starts_ternary(i)))
                || self.at_n_text(i, "*")
            {
                i += 1;
            } else if self.looks_like_nullable_array_rank_specifier(i) {
                i += 1; // ?[
                while self.at_n(i, SyntaxKind::Comma) {
                    i += 1;
                }
                i += 1; // ]
            } else if self.looks_like_array_rank_specifier(i) {
                i += 1;
                while self.at_n(i, SyntaxKind::Comma) {
                    i += 1;
                }
                i += 1; // ]
            } else {
                break;
            }
        }
        Some(i)
    }

    /// When the `<` at `idx` opens something shaped like a type argument list (names,
    /// predefined types, `,`, `.`, `?`, `[]`, `*`, nested lists) closed before `end`, the index
    /// just past its `>`.
    fn scan_type_argument_list(&self, idx: usize, end: usize) -> Option<usize> {
        let mut angle = 0usize;
        let mut paren = 0usize;
        let mut i = idx;
        while i < end {
            let tok = self.peek(i)?;
            match tok.text.as_str() {
                "<" => angle += 1,
                ">" => angle -= 1,
                ">>" => angle = angle.checked_sub(2)?,
                // A tuple type argument (`Flow<int, (A<int>, B), C>`) opens after `<`, `,` or
                // another tuple's `(`.
                "(" if self
                    .peek(i.wrapping_sub(1))
                    .is_some_and(|t| matches!(t.text.as_str(), "<" | "," | "(")) =>
                {
                    paren += 1;
                }
                ")" => paren = paren.checked_sub(1)?,
                "," | "." | "?" | "[" | "]" | "*" | "::" => {}
                _ if matches!(tok.kind, SyntaxKind::Identifier | SyntaxKind::Keyword) => {}
                _ => return None,
            }
            i += 1;
            if angle == 0 {
                return Some(i);
            }
        }
        None
    }

    fn paren_range_looks_like_tuple_type(&self, start: usize, end: usize) -> bool {
        let mut has_comma = false;
        let mut depth = 0usize;
        let mut i = start + 1;
        while i + 1 < end {
            if let Some(tok) = self.peek(i) {
                if tok.text == "<"
                    && let Some(after) = self.scan_type_argument_list(i, end)
                {
                    // Commas of `I<T, U>` do not separate tuple elements.
                    i = after;
                    continue;
                }
                if tok.text == "?[" {
                    depth += 1;
                } else {
                    match tok.kind {
                        SyntaxKind::OpenParen | SyntaxKind::OpenBracket => depth += 1,
                        SyntaxKind::CloseParen | SyntaxKind::CloseBracket => {
                            depth = depth.saturating_sub(1);
                        }
                        SyntaxKind::Comma if depth == 0 => has_comma = true,
                        SyntaxKind::Semicolon | SyntaxKind::OpenBrace => return false,
                        _ => {}
                    }
                }
            }
            i += 1;
        }
        has_comma
    }

    // -------------------------------------------------------------------------
    // Expressions (Pratt parser + Primary + Postfix + LINQ + Lambdas + Patterns)
    // -------------------------------------------------------------------------

    fn parse_expression(&mut self) -> SyntaxElement {
        if self.too_deep() {
            if let Some(tok) = self.bump() {
                return SyntaxElement::Token(tok);
            }
            return SyntaxElement::Node(SyntaxNode::new(SyntaxKind::Error, Vec::new()));
        }
        self.depth += 1;
        let outer_ternaries = std::mem::take(&mut self.ternary_pending);
        let res = self.parse_expr_bp(0);
        self.ternary_pending = outer_ternaries;
        self.depth -= 1;
        res
    }

    fn parse_expr_bp(&mut self, min_bp: u8) -> SyntaxElement {
        // Roslyn's `ParseSubExpressionCore` reads a query at any precedence (a precedence
        // inversion is only a warning: `WRN_PrecedenceInversion`): `a ?? from x in xs ...
        // select x`, `+from ...`, `!from ...`, `a + from ...`, and the operand of a cast or
        // `await`, take the whole query.
        if self.looks_like_query_expression() {
            return SyntaxElement::Node(self.parse_query_expression());
        }
        // A lambda starts at assignment/conditional precedence.
        if min_bp <= 3 && self.looks_like_lambda_expression() {
            return SyntaxElement::Node(self.parse_lambda_expression());
        }

        let mut lhs = self.parse_prefix_or_primary();

        // Postfix & infix loop
        let mut chain_len = 0usize;
        loop {
            chain_len += 1;
            if chain_len > self.max_expression_chain {
                self.error("expression is too long or complex to format");
                break;
            }
            // Postfix operators (highest precedence, ~30)
            if min_bp <= 28 {
                if self.at(SyntaxKind::Dot)
                    || self.at_text("?.")
                    || self.at_text("->")
                    || (self.at_text("?") && self.at_n(1, SyntaxKind::Dot))
                {
                    let mut children = vec![lhs];
                    if self.at_text("?") && self.at_n(1, SyntaxKind::Dot) {
                        self.bump_into(&mut children); // ?
                        self.bump_into(&mut children); // .
                    } else {
                        self.bump_into(&mut children);
                    }
                    if self.at_ident_like() {
                        children.push(self.parse_expr_ident_or_generic());
                    } else if self.at(SyntaxKind::OpenBracket) {
                        // Null-conditional element access when `? .` or unusual spacing
                        children.push(SyntaxElement::Node(self.parse_bracketed_argument_list()));
                    } else {
                        // `x.` with no name: Roslyn's member access gets a missing identifier.
                        self.expected("expected identifier after '.'");
                    }
                    lhs = SyntaxElement::Node(SyntaxNode::new(
                        SyntaxKind::MemberAccessExpression,
                        children,
                    ));
                    continue;
                }
                if self.at(SyntaxKind::OpenParen) {
                    let mut children = vec![lhs];
                    children.push(SyntaxElement::Node(self.parse_argument_list()));
                    lhs = SyntaxElement::Node(SyntaxNode::new(
                        SyntaxKind::InvocationExpression,
                        children,
                    ));
                    continue;
                }
                if self.at(SyntaxKind::OpenBracket)
                    || ((self.at_text("?[")
                        || (self.at_text("?") && self.at_n(1, SyntaxKind::OpenBracket)))
                        && !self.question_bracket_is_ternary())
                {
                    let mut children = vec![lhs];
                    if self.at_text("?") && self.at_n(1, SyntaxKind::OpenBracket) {
                        self.bump_into(&mut children); // ?
                    }
                    children.push(SyntaxElement::Node(self.parse_bracketed_argument_list()));
                    lhs = SyntaxElement::Node(SyntaxNode::new(
                        SyntaxKind::ElementAccessExpression,
                        children,
                    ));
                    continue;
                }
                if self.at_text("++")
                    || self.at_text("--")
                    || (self.at_text("!") && !self.at_eof())
                {
                    let mut children = vec![lhs];
                    self.bump_into(&mut children);
                    lhs = SyntaxElement::Node(SyntaxNode::new(
                        SyntaxKind::PostfixUnaryExpression,
                        children,
                    ));
                    continue;
                }
                // Roslyn's switch expression binds looser than unary operators and casts
                // (`Precedence.Switch`, between multiplicative and range): `-x switch {}` and
                // `await x switch {}` switch on `-x` and `await x`, whose operands are parsed
                // at 27.
                if min_bp <= 26 && self.at_kw("switch") && self.at_n(1, SyntaxKind::OpenBrace) {
                    lhs = SyntaxElement::Node(self.parse_switch_expression(lhs));
                    continue;
                }
                if self.at_kw("with") && self.at_n(1, SyntaxKind::OpenBrace) {
                    let mut children = vec![lhs];
                    self.bump_into(&mut children); // with
                    children.push(SyntaxElement::Node(self.parse_initializer_expression(false)));
                    lhs = SyntaxElement::Node(SyntaxNode::new(SyntaxKind::WithExpression, children));
                    continue;
                }
            }

            // Conditional ternary `? true_expr : false_expr` (right-assoc, bp = 4)
            if self.at_text("?") || self.at_text("?[") {
                let (l_bp, r_bp) = (4u8, 3u8);
                if l_bp < min_bp {
                    break;
                }
                let mut children = vec![lhs];
                // (`c ?[1] : [2]`: the `[` starts a collection expression.)
                self.bump_question_split_into(&mut children); // ?
                self.ternary_pending += 1;
                let when_true = self.parse_expr_bp(0);
                self.ternary_pending -= 1;
                children.push(when_true);
                self.expect_kind(
                    SyntaxKind::Colon,
                    "expected ':' in conditional expression",
                    &mut children,
                );
                let when_false = self.parse_expr_bp(r_bp);
                children.push(when_false);
                lhs = SyntaxElement::Node(SyntaxNode::new(
                    SyntaxKind::ConditionalExpression,
                    children,
                ));
                continue;
            }

            // `is` pattern expression
            if self.at_kw("is") {
                let l_bp = 18u8;
                if l_bp < min_bp {
                    break;
                }
                let mut children = vec![lhs];
                self.bump_into(&mut children); // is
                // `x is A | B` is `(x is A) | B`, even inside a case label or switch arm.
                let prev_bp = std::mem::replace(&mut self.pattern_min_bp, PATTERN_BP_AFTER_IS);
                self.parse_pattern(&mut children);
                self.pattern_min_bp = prev_bp;
                lhs = SyntaxElement::Node(SyntaxNode::new(SyntaxKind::BinaryExpression, children));
                continue;
            }

            // `as` type-cast expression
            if self.at_kw("as") {
                let l_bp = 18u8;
                if l_bp < min_bp {
                    break;
                }
                let mut children = vec![lhs];
                self.bump_into(&mut children); // as
                let ty = self.parse_type_in_expr();
                children.push(ty);
                lhs = SyntaxElement::Node(SyntaxNode::new(SyntaxKind::BinaryExpression, children));
                continue;
            }

            // Range operator `a..b` or open-ended `a..`
            if self.at_text("..") {
                let (l_bp, r_bp) = (25u8, 26u8);
                if l_bp < min_bp {
                    break;
                }
                let mut children = vec![lhs];
                self.bump_into(&mut children); // ..
                if self.can_start_expression() {
                    let rhs = self.parse_expr_bp(r_bp);
                    children.push(rhs);
                    lhs = SyntaxElement::Node(SyntaxNode::new(
                        SyntaxKind::BinaryExpression,
                        children,
                    ));
                } else {
                    lhs = SyntaxElement::Node(SyntaxNode::new(
                        SyntaxKind::PostfixUnaryExpression,
                        children,
                    ));
                }
                continue;
            }

            // Standard binary & assignment operators
            let Some((l_bp, r_bp, is_assign)) = self.infix_binding_power() else {
                break;
            };
            if l_bp < min_bp {
                break;
            }
            let mut children = vec![lhs];
            self.bump_into(&mut children); // operator
            let rhs = if is_assign && self.at(SyntaxKind::OpenBrace) {
                // `{` is no expression term (`ParseTerm`): outside the named assignments of
                // an object initializer (`ParseObjectInitializerNamedAssignment`, parsed in
                // `parse_initializer_expression`), Roslyn's right operand is a missing
                // identifier and the `{` is left to what follows (a block after the
                // statement's missing `;`).
                self.expected("expected expression");
                SyntaxElement::Node(SyntaxNode::new(SyntaxKind::Error, Vec::new()))
            } else {
                self.parse_expr_bp(r_bp)
            };
            children.push(rhs);
            let kind = if is_assign {
                SyntaxKind::AssignmentExpression
            } else {
                SyntaxKind::BinaryExpression
            };
            lhs = SyntaxElement::Node(SyntaxNode::new(kind, children));
        }

        lhs
    }

    fn infix_binding_power(&self) -> Option<(u8, u8, bool)> {
        if !self.at(SyntaxKind::Operator) {
            return None;
        }
        let op = self.current_text();
        match op {
            "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "&=" | "|=" | "^=" | "<<=" | ">>="
            | ">>>=" | "??=" => Some((2, 1, true)),
            "??" => Some((6, 5, false)),
            "||" => Some((7, 8, false)),
            "&&" => Some((9, 10, false)),
            "|" => Some((11, 12, false)),
            "^" => Some((13, 14, false)),
            "&" => Some((15, 16, false)),
            "==" | "!=" => Some((17, 18, false)),
            "<" | ">" | "<=" | ">=" => Some((19, 20, false)),
            "<<" | ">>" | ">>>" => Some((21, 22, false)),
            "+" | "-" => Some((23, 24, false)),
            "*" | "/" | "%" => Some((25, 26, false)),
            _ => None,
        }
    }

    fn parse_prefix_or_primary(&mut self) -> SyntaxElement {
        // `throw expr`
        if self.at_kw("throw") {
            let mut children = Vec::new();
            self.bump_into(&mut children);
            if self.can_start_expression() {
                children.push(self.parse_expr_bp(0));
            }
            return SyntaxElement::Node(SyntaxNode::new(SyntaxKind::ThrowExpression, children));
        }

        // `await expr` (`await.Member` uses `await` as an ordinary identifier)
        if self.at_kw("await") && !self.at_n(1, SyntaxKind::Dot) {
            let mut children = Vec::new();
            self.bump_into(&mut children);
            children.push(self.parse_expr_bp(27));
            return SyntaxElement::Node(SyntaxNode::new(SyntaxKind::AwaitExpression, children));
        }

        // Prefix unary operators: `+`, `-`, `!`, `~`, `++`, `--`, `^`, `&`, `*`, `..`, `ref`
        if (self.at(SyntaxKind::Operator)
            && matches!(
                self.current_text(),
                "+" | "-" | "!" | "~" | "++" | "--" | "^" | "&" | "*" | ".."
            ))
            || self.at_kw("ref")
        {
            let mut children = Vec::new();
            let is_range = self.at_text("..");
            self.bump_into(&mut children);
            if is_range && self.looks_like_query_expression() {
                // Spread of a query in a collection expression: `[.. from x in xs select x]`.
                children.push(SyntaxElement::Node(self.parse_query_expression()));
            } else if !is_range || self.can_start_expression() {
                children.push(self.parse_expr_bp(27));
            }
            return SyntaxElement::Node(SyntaxNode::new(
                SyntaxKind::PrefixUnaryExpression,
                children,
            ));
        }

        // Cast expression `(Type)expr`
        if self.at(SyntaxKind::OpenParen) && self.looks_like_cast() {
            let mut children = Vec::new();
            self.bump_into(&mut children); // (
            let ty = self.parse_type();
            children.push(ty);
            self.expect_kind(SyntaxKind::CloseParen, "expected ')' in cast", &mut children);
            // (A query operand is the whole query: see `parse_expr_bp`.)
            let operand = self.parse_expr_bp(27);
            children.push(operand);
            return SyntaxElement::Node(SyntaxNode::new(SyntaxKind::CastExpression, children));
        }

        self.parse_primary_expression()
    }

    fn parse_primary_expression(&mut self) -> SyntaxElement {
        match self.current() {
            SyntaxKind::NumericLiteral | SyntaxKind::StringLiteral | SyntaxKind::CharLiteral => {
                return SyntaxElement::Token(self.bump().unwrap());
            }
            SyntaxKind::OpenParen => {
                return SyntaxElement::Node(self.parse_tuple_or_paren_expr());
            }
            SyntaxKind::OpenBracket => {
                return SyntaxElement::Node(self.parse_collection_expression());
            }
            SyntaxKind::OpenBrace => {
                return SyntaxElement::Node(self.parse_initializer_expression(false));
            }
            _ => {}
        }

        if self.at_kw("true") || self.at_kw("false") || self.at_kw("null") || self.at_kw("this") || self.at_kw("base") {
            return SyntaxElement::Token(self.bump().unwrap());
        }

        if self.at_kw("typeof") {
            return SyntaxElement::Node(self.parse_typeof_expression());
        }
        if self.at_kw("nameof") && self.at_n(1, SyntaxKind::OpenParen) {
            return SyntaxElement::Node(self.parse_nameof_expression());
        }
        if self.at_kw("default") {
            return SyntaxElement::Node(self.parse_default_expression());
        }
        if self.at_kw("sizeof") && self.at_n(1, SyntaxKind::OpenParen) {
            let mut children = Vec::new();
            self.bump_into(&mut children); // sizeof
            self.bump_into(&mut children); // (
            let ty = self.parse_type();
            children.push(ty);
            self.expect_kind(SyntaxKind::CloseParen, "expected ')'", &mut children);
            return SyntaxElement::Node(SyntaxNode::new(SyntaxKind::TypeOfExpression, children));
        }
        // C# 15 (preview) `unsafe(expr)`, parsed like `checked(expr)`.
        if (self.at_kw("checked") || self.at_kw("unchecked") || self.at_kw("unsafe"))
            && self.at_n(1, SyntaxKind::OpenParen)
        {
            let mut children = Vec::new();
            self.bump_into(&mut children); // checked / unchecked / unsafe
            self.bump_into(&mut children); // (
            let expr = self.parse_expression();
            children.push(expr);
            self.expect_kind(SyntaxKind::CloseParen, "expected ')'", &mut children);
            return SyntaxElement::Node(SyntaxNode::new(
                SyntaxKind::ParenthesizedExpression,
                children,
            ));
        }
        if self.at_kw("new") {
            return SyntaxElement::Node(self.parse_new_expression());
        }
        if self.at_kw("stackalloc") {
            return SyntaxElement::Node(self.parse_stackalloc_expression());
        }
        if self.at_kw("delegate") {
            return SyntaxElement::Node(self.parse_anonymous_method_expression());
        }
        // Deconstruction `var (a, b) = expr`
        if self.at_kw("var") && self.at_n(1, SyntaxKind::OpenParen) {
            let mut children = Vec::new();
            self.bump_into(&mut children); // var
            children.push(SyntaxElement::Node(self.parse_tuple_or_paren_expr()));
            return SyntaxElement::Node(SyntaxNode::new(SyntaxKind::TupleExpression, children));
        }
        if self.is_predefined_type_at(0) {
            return SyntaxElement::Token(self.bump().unwrap());
        }
        if self.at_ident_like() {
            return self.parse_expr_ident_or_generic();
        }

        // Error recovery: emit an Error node consuming nothing if at structural closer, else 1 token
        if matches!(
            self.current(),
            SyntaxKind::Eof
                | SyntaxKind::Semicolon
                | SyntaxKind::CloseParen
                | SyntaxKind::CloseBrace
                | SyntaxKind::CloseBracket
                | SyntaxKind::Comma
                | SyntaxKind::Colon
        ) || self.infix_binding_power().is_some()
        {
            // Before a binary operator (`> x`), Roslyn's ParseTerm also returns a missing
            // identifier, and the operator then takes it as its left operand.
            self.expected("expected expression");
            SyntaxElement::Node(SyntaxNode::new(SyntaxKind::Error, Vec::new()))
        } else {
            let mut children = Vec::new();
            self.skip_token("unexpected token in expression", &mut children);
            SyntaxElement::Node(SyntaxNode::new(SyntaxKind::Error, children))
        }
    }

    fn parse_expr_ident_or_generic(&mut self) -> SyntaxElement {
        let mut node = SyntaxElement::Token(self.bump().unwrap());

        // `global::Foo`
        if self.at_text("::") {
            let mut children = vec![node];
            self.bump_into(&mut children);
            if self.at_ident_like() {
                children.push(self.parse_expr_ident_or_generic());
            }
            return SyntaxElement::Node(SyntaxNode::new(SyntaxKind::QualifiedName, children));
        }

        // Generic name `Foo<T>` using C# spec §6.2.5 disambiguation
        if self.at_text("<") && self.looks_like_expr_type_argument_list() {
            let mut children = vec![node];
            children.push(SyntaxElement::Node(self.parse_type_argument_list()));
            node = SyntaxElement::Node(SyntaxNode::new(SyntaxKind::GenericName, children));
        }
        node
    }

    fn looks_like_expr_type_argument_list(&self) -> bool {
        self.expr_type_argument_list_end(0).is_some()
    }

    /// When the `<` at lookahead position `start` opens the type argument list of a generic
    /// name in an expression (by the tokens that follow it), the index just past its `>`.
    fn expr_type_argument_list_end(&self, start: usize) -> Option<usize> {
        let after = self.scan_angle_brackets(start)?;
        self.follows_expr_type_argument_list(after).then_some(after)
    }

    fn follows_expr_type_argument_list(&self, after: usize) -> bool {
        let Some(next) = self.peek(after) else {
            return true;
        };
        matches!(
            next.kind,
            SyntaxKind::OpenParen
                | SyntaxKind::CloseParen
                | SyntaxKind::CloseBracket
                | SyntaxKind::CloseBrace
                | SyntaxKind::Colon
                | SyntaxKind::Semicolon
                | SyntaxKind::Comma
                | SyntaxKind::Dot
                | SyntaxKind::OpenBracket
                | SyntaxKind::Eof
        ) || matches!(
            next.text.as_str(),
            "?" | "?." | "?[" | "==" | "!=" | "&&" | "||" | "|" | "^" | "&" | "??" | "=>" | "is" | "as"
        )
    }

    fn parse_typeof_expression(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("typeof", "expected 'typeof'", &mut children);
        self.expect_kind(SyntaxKind::OpenParen, "expected '('", &mut children);
        if !self.at(SyntaxKind::CloseParen) && !self.at_eof() {
            let ty = self.parse_type();
            children.push(ty);
        }
        self.expect_kind(SyntaxKind::CloseParen, "expected ')'", &mut children);
        SyntaxNode::new(SyntaxKind::TypeOfExpression, children)
    }

    fn parse_nameof_expression(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("nameof", "expected 'nameof'", &mut children);
        self.expect_kind(SyntaxKind::OpenParen, "expected '('", &mut children);
        if !self.at(SyntaxKind::CloseParen) && !self.at_eof() {
            let expr = self.parse_expression();
            children.push(expr);
        }
        self.expect_kind(SyntaxKind::CloseParen, "expected ')'", &mut children);
        SyntaxNode::new(SyntaxKind::NameOfExpression, children)
    }

    fn parse_default_expression(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("default", "expected 'default'", &mut children);
        if self.at(SyntaxKind::OpenParen) {
            self.bump_into(&mut children);
            if !self.at(SyntaxKind::CloseParen) && !self.at_eof() {
                let ty = self.parse_type();
                children.push(ty);
            }
            self.expect_kind(SyntaxKind::CloseParen, "expected ')'", &mut children);
        }
        SyntaxNode::new(SyntaxKind::DefaultExpression, children)
    }

    fn parse_new_expression(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("new", "expected 'new'", &mut children);

        // 1. Anonymous object creation: `new { A = 1, b.C }`
        if self.at(SyntaxKind::OpenBrace) {
            children.push(SyntaxElement::Node(self.parse_initializer_expression(false)));
            return SyntaxNode::new(SyntaxKind::AnonymousObjectCreationExpression, children);
        }

        // 2. Target-typed object creation (C# 9): `new(...)` / `new() { ... }`
        //    (Unless it's a tuple type like `new (string A, int B)[] { ... }` or `new (int, int)(1, 2)`.)
        if self.at(SyntaxKind::OpenParen) && !self.looks_like_new_tuple_type() {
            children.push(SyntaxElement::Node(self.parse_argument_list()));
            if self.at(SyntaxKind::OpenBrace) {
                children.push(SyntaxElement::Node(self.parse_initializer_expression(true)));
            }
            return SyntaxNode::new(SyntaxKind::ObjectCreationExpression, children);
        }

        // 3. Implicitly-typed array creation: `new[] { 1, 2 }` / `new[,] { ... }`
        if self.at(SyntaxKind::OpenBracket) {
            self.bump_into(&mut children); // [
            while self.at(SyntaxKind::Comma) {
                self.bump_into(&mut children);
            }
            self.expect_kind(SyntaxKind::CloseBracket, "expected ']'", &mut children);
            if self.at(SyntaxKind::OpenBrace) {
                children.push(SyntaxElement::Node(self.parse_initializer_expression(false)));
            }
            return SyntaxNode::new(SyntaxKind::ArrayCreationExpression, children);
        }

        // 4. Parse non-array base type, then check if followed by `[expr]` (array creation) or `(`/`{`
        let ty = self.parse_type_for_new();
        let is_array = self.at(SyntaxKind::OpenBracket)
            || matches!(&ty, SyntaxElement::Node(n) if n.kind() == SyntaxKind::ArrayType);
        children.push(ty);

        if is_array {
            while self.at(SyntaxKind::OpenBracket) {
                children.push(SyntaxElement::Node(self.parse_bracketed_argument_list()));
            }
            if self.at(SyntaxKind::OpenBrace) {
                children.push(SyntaxElement::Node(self.parse_initializer_expression(false)));
            }
            return SyntaxNode::new(SyntaxKind::ArrayCreationExpression, children);
        }

        if self.at(SyntaxKind::OpenParen) {
            children.push(SyntaxElement::Node(self.parse_argument_list()));
        }
        if self.at(SyntaxKind::OpenBrace) {
            children.push(SyntaxElement::Node(self.parse_initializer_expression(true)));
        }
        SyntaxNode::new(SyntaxKind::ObjectCreationExpression, children)
    }

    fn looks_like_new_tuple_type(&self) -> bool {
        if !self.at(SyntaxKind::OpenParen) {
            return false;
        }
        let Some(after_paren) =
            self.scan_balanced_delim(0, SyntaxKind::OpenParen, SyntaxKind::CloseParen)
        else {
            return false;
        };
        if !self.paren_range_looks_like_tuple_type(0, after_paren) {
            return false;
        }
        if self.at_n_text(after_paren, "?[") {
            return true;
        }
        let next = if self.at_n_text(after_paren, "?") {
            if self.question_starts_ternary(after_paren) {
                return false;
            }
            after_paren + 1
        } else {
            after_paren
        };
        self.at_n(next, SyntaxKind::OpenBracket) || self.at_n(next, SyntaxKind::OpenParen)
    }

    fn parse_type_for_new(&mut self) -> SyntaxElement {
        // `new delegate*<int, void>[n]`: Roslyn's ParseType reads a function pointer element
        // type here like anywhere else (ParseFunctionPointerTypeSyntax).
        let mut ty = if self.at_function_pointer_type() {
            self.parse_function_pointer_type()
        } else if self.at(SyntaxKind::OpenParen) {
            SyntaxElement::Node(self.parse_tuple_type())
        } else if self.is_predefined_type_at(0) {
            SyntaxElement::Token(self.bump().unwrap())
        } else {
            self.parse_name()
        };

        loop {
            if self.at_text("?") || self.at_text("?[") {
                let mut children = vec![ty];
                self.bump_question_split_into(&mut children);
                ty = SyntaxElement::Node(SyntaxNode::new(SyntaxKind::NullableType, children));
            } else if self.at(SyntaxKind::OpenBracket) && self.looks_like_array_rank_specifier(0) {
                let mut children = vec![ty];
                self.bump_into(&mut children);
                while self.at(SyntaxKind::Comma) {
                    self.bump_into(&mut children);
                }
                self.expect_kind(SyntaxKind::CloseBracket, "expected ']'", &mut children);
                ty = SyntaxElement::Node(SyntaxNode::new(SyntaxKind::ArrayType, children));
            } else if self.at_text("*") {
                // Pointer element type: `new void*[3][]`, `new int*[n]`
                let mut children = vec![ty];
                self.bump_into(&mut children);
                ty = SyntaxElement::Node(SyntaxNode::new(SyntaxKind::TokenTree, children));
            } else {
                break;
            }
        }
        ty
    }

    fn parse_stackalloc_expression(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("stackalloc", "expected 'stackalloc'", &mut children);
        if self.at(SyntaxKind::OpenBracket) {
            self.bump_into(&mut children);
            self.expect_kind(SyntaxKind::CloseBracket, "expected ']'", &mut children);
        } else {
            let ty = self.parse_type_for_new();
            children.push(ty);
            if self.at(SyntaxKind::OpenBracket) {
                children.push(SyntaxElement::Node(self.parse_bracketed_argument_list()));
            }
        }
        if self.at(SyntaxKind::OpenBrace) {
            children.push(SyntaxElement::Node(self.parse_initializer_expression(false)));
        }
        SyntaxNode::new(SyntaxKind::ArrayCreationExpression, children)
    }

    /// An initializer (`{ ... }`). With `allow_semicolon` (an object or collection
    /// initializer: `ParseObjectOrCollectionInitializer`), a `;` separates the members like a
    /// `,`; an array, anonymous object, `with` or complex element initializer stops there.
    fn parse_initializer_expression(&mut self, allow_semicolon: bool) -> SyntaxNode {
        let mut children = Vec::new();
        let prev_when = self.in_switch_arm_when;
        self.in_switch_arm_when = false;
        self.expect_kind(SyntaxKind::OpenBrace, "expected '{'", &mut children);
        while !self.at_eof() && !self.at(SyntaxKind::CloseBrace) {
            let before = self.steps;
            if self.at(SyntaxKind::OpenBrace) {
                children.push(SyntaxElement::Node(self.parse_initializer_expression(false)));
            } else if self.at(SyntaxKind::OpenBracket) && self.looks_like_indexer_initializer() {
                // Dictionary/indexer initializer: `["key"] = value`
                let mut assign = Vec::new();
                assign.push(SyntaxElement::Node(self.parse_bracketed_argument_list()));
                if self.at_text("=") {
                    self.bump_into(&mut assign);
                    assign.push(self.parse_variable_initializer());
                }
                children.push(SyntaxElement::Node(SyntaxNode::new(
                    SyntaxKind::AssignmentExpression,
                    assign,
                )));
            } else if self.at_ident_like()
                && self.at_n_text(1, "=")
                && self.at_n(2, SyntaxKind::OpenBrace)
            {
                // A named assignment (`IsNamedAssignment`) whose value is an initializer:
                // `ParseObjectInitializerNamedAssignment` reads `{` with
                // `ParseExpressionOrInitializer`.
                let mut assign = Vec::new();
                self.bump_into(&mut assign);
                self.bump_into(&mut assign);
                assign.push(SyntaxElement::Node(self.parse_initializer_expression(true)));
                children.push(SyntaxElement::Node(SyntaxNode::new(
                    SyntaxKind::AssignmentExpression,
                    assign,
                )));
            } else {
                children.push(self.parse_expression());
            }

            if self.at(SyntaxKind::Comma) {
                self.bump_into(&mut children);
            } else if allow_semicolon && self.at(SyntaxKind::Semicolon) {
                self.bump_semicolon_as_separator(&mut children);
            } else if !self.at(SyntaxKind::CloseBrace) {
                if self.token_starts_else_or_elif_branch(0) {
                    self.consume_preprocessor_alt_branch(&mut children);
                } else if self.steps == before {
                    self.skip_token("unexpected token in initializer", &mut children);
                } else if self.can_start_expression_at(0) {
                    // Roslyn's `ParseCommaSeparatedSyntaxList` takes a token that can start
                    // another member for one, after a missing `,`.
                    self.expected("expected ','");
                } else {
                    break;
                }
            }
        }
        self.expect_kind(
            SyntaxKind::CloseBrace,
            "expected '}' to close initializer",
            &mut children,
        );
        self.in_switch_arm_when = prev_when;
        SyntaxNode::new(SyntaxKind::InitializerExpression, children)
    }

    fn looks_like_indexer_initializer(&self) -> bool {
        self.scan_balanced_delim(0, SyntaxKind::OpenBracket, SyntaxKind::CloseBracket)
            .is_some_and(|after| self.at_n_text(after, "="))
    }

    fn parse_collection_expression(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        let prev_when = self.in_switch_arm_when;
        self.in_switch_arm_when = false;
        self.expect_kind(SyntaxKind::OpenBracket, "expected '['", &mut children);
        while !self.at_eof() && !self.at(SyntaxKind::CloseBracket) {
            let before = self.steps;
            let expr = if self.at_text("..") && self.can_start_expression_at(1) {
                // A spread element `.. expr` takes a whole expression: `[.. a ?? []]` spreads
                // `a ?? []`, unlike the range `..a ?? b` (`(..a) ?? b`).
                let mut spread = Vec::new();
                self.bump_into(&mut spread);
                spread.push(self.parse_expression());
                SyntaxElement::Node(SyntaxNode::new(SyntaxKind::PrefixUnaryExpression, spread))
            } else {
                self.parse_expression()
            };
            children.push(expr);
            if self.at(SyntaxKind::Comma) {
                self.bump_into(&mut children);
            } else if !self.at(SyntaxKind::CloseBracket) {
                if self.steps == before {
                    self.skip_token("unexpected token in collection expression", &mut children);
                } else {
                    break;
                }
            }
        }
        self.expect_kind(
            SyntaxKind::CloseBracket,
            "expected ']' to close collection expression",
            &mut children,
        );
        self.in_switch_arm_when = prev_when;
        SyntaxNode::new(SyntaxKind::CollectionExpression, children)
    }

    fn parse_tuple_or_paren_expr(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        let prev_when = self.in_switch_arm_when;
        self.in_switch_arm_when = false;
        self.expect_kind(SyntaxKind::OpenParen, "expected '('", &mut children);
        let mut has_comma = false;
        while !self.at_eof() && !self.at(SyntaxKind::CloseParen) {
            let before = self.steps;
            // Named tuple element `name: expr`
            if self.at_ident_like() && self.at_n(1, SyntaxKind::Colon) {
                self.bump_into(&mut children);
                self.bump_into(&mut children);
                if !self.at(SyntaxKind::Comma) && !self.at(SyntaxKind::CloseParen) {
                    children.push(self.parse_expression());
                }
            } else if self.looks_like_tuple_var_element() {
                // Deconstruction element `(int a, var b) = ...`
                let ty = self.parse_type();
                children.push(ty);
                if self.at_ident_like() {
                    self.bump_into(&mut children);
                }
            } else {
                children.push(self.parse_expression());
            }

            if self.at(SyntaxKind::Comma) {
                has_comma = true;
                self.bump_into(&mut children);
            } else if !self.at(SyntaxKind::CloseParen) {
                if self.steps == before {
                    self.skip_token("unexpected token in parenthesized expression", &mut children);
                } else {
                    break;
                }
            }
        }
        self.expect_kind(SyntaxKind::CloseParen, "expected ')'", &mut children);
        self.in_switch_arm_when = prev_when;
        let kind = if has_comma {
            SyntaxKind::TupleExpression
        } else {
            SyntaxKind::ParenthesizedExpression
        };
        SyntaxNode::new(kind, children)
    }

    fn looks_like_tuple_var_element(&self) -> bool {
        if let Some(after_ty) = self.scan_type_lookahead(0) {
            // A pointer type cannot be a tuple element type: `(p * s)` and `(a * b, c)` are
            // multiplications, as Roslyn parses them.
            if (0..after_ty).any(|k| self.peek(k).is_some_and(|t| t.text == "*")) {
                return false;
            }
            return self.at_n_ident_like(after_ty)
                && matches!(
                    self.peek(after_ty + 1).map(|t| t.kind),
                    Some(SyntaxKind::Comma | SyntaxKind::CloseParen)
                );
        }
        false
    }

    // -------------------------------------------------------------------------
    // Lambdas & Anonymous Methods
    // -------------------------------------------------------------------------

    fn looks_like_lambda_expression(&self) -> bool {
        if self.in_switch_arm_when {
            return false;
        }
        let mut idx = self.skip_attributes_lookahead(0);
        // `static`/`async` modifiers, unless the word is the parameter (`async async => ...`).
        while self.peek(idx).is_some_and(|t| {
            t.kind.is_keyword() && matches!(t.text.as_str(), "static" | "async")
        }) && !self.at_n_text(idx + 1, "=>")
        {
            idx += 1;
        }
        // `async delegate { }`, `static delegate (int x) { }`: an anonymous method with
        // modifiers (a plain `delegate` is parsed elsewhere).
        if idx > 0
            && self.at_n_kw(idx, "delegate")
            && (self.at_n(idx + 1, SyntaxKind::OpenParen) || self.at_n(idx + 1, SyntaxKind::OpenBrace))
        {
            return true;
        }
        // Single untyped parameter: `x => ...`
        if self.at_n_ident_like(idx) && self.at_n_text(idx + 1, "=>") {
            return true;
        }
        // Parenthesized parameters: `(...) => ...`, or a tuple return type:
        // `(A, B) ((A, B) t) => t`.
        if self.at_n(idx, SyntaxKind::OpenParen) {
            if let Some(after) =
                self.scan_balanced_delim(idx, SyntaxKind::OpenParen, SyntaxKind::CloseParen)
            {
                return self.at_n_text(after, "=>") || self.tuple_return_type_lambda_at(idx);
            }
            return false;
        }
        // Explicit return type lambda (C# 10): `int (int x) => x` or `ref int (ref int x) => ref x`
        if self.at_n_kw(idx, "ref") {
            idx += 1;
            if self.at_n_kw(idx, "readonly") {
                idx += 1;
            }
        }
        if let Some(after_ty) = self.scan_type_lookahead(idx)
            && self.at_n(after_ty, SyntaxKind::OpenParen)
            && let Some(after_paren) =
                self.scan_balanced_delim(after_ty, SyntaxKind::OpenParen, SyntaxKind::CloseParen)
        {
            // `b ? (x) => 1 : (x) => 2` is a conditional, not a lambda returning `b?`; but
            // `DateTimeOffset? (e) => e.Value` is a lambda. With a nullable named return type,
            // the lambda reading wins unless a `:` later closes the enclosing conditional.
            let conditional = self.peek(after_ty - 1).is_some_and(|t| t.text == "?")
                && !self.is_predefined_type_at(idx)
                && self.colon_closes_enclosing_conditional(after_paren + 1);
            return !conditional && self.at_n_text(after_paren, "=>");
        }
        false
    }

    /// `(A, B) (...) =>` at lookahead position `idx`: a lambda whose return type is a tuple.
    fn tuple_return_type_lambda_at(&self, idx: usize) -> bool {
        let Some(after_ty) = self.scan_type_lookahead(idx) else {
            return false;
        };
        self.at_n(idx, SyntaxKind::OpenParen)
            && self.at_n(after_ty, SyntaxKind::OpenParen)
            && self
                .scan_balanced_delim(after_ty, SyntaxKind::OpenParen, SyntaxKind::CloseParen)
                .is_some_and(|after| self.at_n_text(after, "=>"))
    }

    /// Scanning from lookahead position `start` to the end of the current expression,
    /// whether a `:` appears that is not matched by a `?` after `start` (so it belongs to a
    /// conditional expression that began before `start`).
    fn colon_closes_enclosing_conditional(&self, start: usize) -> bool {
        let mut depth = 0usize;
        let mut pending_questions = 0usize;
        let mut i = start;
        while let Some(tok) = self.peek(i) {
            match tok.kind {
                SyntaxKind::Eof => return false,
                SyntaxKind::OpenParen | SyntaxKind::OpenBracket | SyntaxKind::OpenBrace => {
                    depth += 1;
                }
                SyntaxKind::CloseParen | SyntaxKind::CloseBracket | SyntaxKind::CloseBrace => {
                    if depth == 0 {
                        return false;
                    }
                    depth -= 1;
                }
                SyntaxKind::Comma | SyntaxKind::Semicolon if depth == 0 => return false,
                SyntaxKind::Colon if depth == 0 => {
                    if pending_questions == 0 {
                        return true;
                    }
                    pending_questions -= 1;
                }
                // (The `?` of a nullable type argument, `F<object?>(x)`, is no conditional.)
                _ if tok.text == "<"
                    && let Some(after) = self.expr_type_argument_list_end(i) =>
                {
                    i = after;
                    continue;
                }
                _ if depth == 0 && tok.text == "?" => pending_questions += 1,
                _ => {}
            }
            i += 1;
        }
        false
    }

    fn parse_lambda_expression(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.parse_attribute_lists(&mut children);
        while self.peek(0).is_some_and(|t| {
            t.kind.is_keyword() && matches!(t.text.as_str(), "static" | "async")
        }) && !self.at_n_text(1, "=>")
        {
            self.bump_into(&mut children);
        }

        // Anonymous method with modifiers: `async delegate (int x) { }`.
        if self.at_kw("delegate") {
            self.bump_into(&mut children);
            if self.at(SyntaxKind::OpenParen) {
                children.push(SyntaxElement::Node(self.parse_parameter_list()));
            }
            children.push(SyntaxElement::Node(self.parse_block()));
            return SyntaxNode::new(SyntaxKind::LambdaExpression, children);
        }

        if self.at_ident_like() && self.at_n_text(1, "=>") {
            self.bump_into(&mut children); // single param
        } else if self.at(SyntaxKind::OpenParen) && !self.tuple_return_type_lambda_at(0) {
            children.push(SyntaxElement::Node(self.parse_lambda_parameter_list()));
        } else {
            // Explicit return type on lambda
            if self.at_kw("ref") {
                self.bump_into(&mut children);
                if self.at_kw("readonly") {
                    self.bump_into(&mut children);
                }
            }
            let ret_ty = self.parse_type();
            children.push(ret_ty);
            if self.at(SyntaxKind::OpenParen) {
                children.push(SyntaxElement::Node(self.parse_lambda_parameter_list()));
            }
        }

        self.expect_text("=>", "expected '=>' in lambda expression", &mut children);
        if self.at(SyntaxKind::OpenBrace) {
            children.push(SyntaxElement::Node(self.parse_block()));
        } else {
            children.push(self.parse_expression());
        }
        SyntaxNode::new(SyntaxKind::LambdaExpression, children)
    }

    fn parse_anonymous_method_expression(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("delegate", "expected 'delegate'", &mut children);
        if self.at(SyntaxKind::OpenParen) {
            children.push(SyntaxElement::Node(self.parse_parameter_list()));
        }
        children.push(SyntaxElement::Node(self.parse_block()));
        SyntaxNode::new(SyntaxKind::LambdaExpression, children)
    }

    // -------------------------------------------------------------------------
    // Switch Expressions & Patterns (C# 7–14)
    // -------------------------------------------------------------------------

    fn parse_switch_expression(&mut self, governing: SyntaxElement) -> SyntaxNode {
        let mut children = vec![governing];
        let prev_when = self.in_switch_arm_when;
        self.in_switch_arm_when = false;
        self.expect_text("switch", "expected 'switch'", &mut children);
        if self.expect_kind(
            SyntaxKind::OpenBrace,
            "expected '{' in switch expression",
            &mut children,
        ) {
            // Roslyn's `parseSwitchExpressionArms`: arms follow each other until `}`, with a
            // missing `,` between two arms and a `;` taken as a `,` (a missing comma before
            // the skipped `;`). An arm that consumes nothing (its pattern, `=>` and expression
            // all missing) is dropped and ends the list.
            while !self.at_eof() && !self.at(SyntaxKind::CloseBrace) {
                let before = self.steps;
                let errors_before = self.errors.len();
                let arm = self.parse_switch_expression_arm();
                if self.steps == before && !self.at(SyntaxKind::Comma) {
                    self.errors.truncate(errors_before);
                    break;
                }
                children.push(SyntaxElement::Node(arm));
                if self.at(SyntaxKind::Comma) {
                    self.bump_into(&mut children);
                } else if self.at(SyntaxKind::Semicolon) {
                    self.expected("expected ',' between switch expression arms");
                    self.skip_token("';' in switch expression", &mut children);
                } else if !self.at(SyntaxKind::CloseBrace) && !self.at_eof() {
                    self.expected("expected ',' between switch expression arms");
                }
            }
            self.expect_kind(
                SyntaxKind::CloseBrace,
                "expected '}' to close switch expression",
                &mut children,
            );
        }
        self.in_switch_arm_when = prev_when;
        SyntaxNode::new(SyntaxKind::SwitchExpression, children)
    }

    fn parse_switch_expression_arm(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        // Like Roslyn, help out a switch statement being converted: an errant `case` is
        // skipped and a `:` is taken as `=>` (a missing `=>` before the skipped `:`).
        if self.at_kw("case") {
            self.skip_token("'case' in switch expression arm", &mut children);
        }
        self.parse_nested_pattern(&mut children);
        if self.at_kw("when") {
            self.bump_into(&mut children);
            let prev_when = self.in_switch_arm_when;
            self.in_switch_arm_when = true;
            children.push(self.parse_expression());
            self.in_switch_arm_when = prev_when;
        }
        if self.at(SyntaxKind::Colon) {
            self.expected("expected '=>' in switch arm");
            self.skip_token("':' in switch expression arm", &mut children);
        } else {
            self.expect_text("=>", "expected '=>' in switch arm", &mut children);
        }
        if !self.at(SyntaxKind::Comma) && !self.at(SyntaxKind::CloseBrace) && !self.at_eof() {
            children.push(self.parse_expression());
        }
        SyntaxNode::new(SyntaxKind::SwitchExpressionArm, children)
    }

    /// Parses C# 7–14 patterns: constant, relational (`> 0`), logical (`and`, `or`, `not`),
    /// type/declaration (`int x`), `var x`, discard `_`, positional `(a, b)`,
    /// property `{ Name: "foo" }`, and list/slice `[1, .. var rest, 5]`.
    fn parse_pattern(&mut self, out: &mut Vec<SyntaxElement>) {
        if self.too_deep() {
            self.bump_into(out);
            return;
        }
        self.depth += 1;
        self.parse_or_pattern(out);
        self.depth -= 1;
    }

    /// A pattern whose constants may contain bitwise operators (case labels, switch arms,
    /// and subpatterns inside `( )`, `[ ]` and `{ }`).
    fn parse_nested_pattern(&mut self, out: &mut Vec<SyntaxElement>) {
        let prev = self.pattern_min_bp;
        self.pattern_min_bp = PATTERN_BP_NESTED;
        self.parse_pattern(out);
        self.pattern_min_bp = prev;
    }

    /// Whether a `(` starting a pattern opens a cast in a constant pattern, like
    /// `(int)SyntaxKind.VoidKeyword` or `(byte)'\r'`, rather than a parenthesized or
    /// positional pattern.
    fn pattern_starts_with_cast(&self) -> bool {
        if !self.scan_cast(true) {
            return false;
        }
        let Some(after_ty) = self.scan_type_lookahead(1) else {
            return false;
        };
        !self
            .peek(after_ty + 1)
            .is_some_and(|t| matches!(t.text.as_str(), "when" | "and" | "or" | "not" | "=>"))
    }

    fn parse_or_pattern(&mut self, out: &mut Vec<SyntaxElement>) {
        self.parse_and_pattern(out);
        while self.at_kw("or") {
            self.bump_into(out);
            self.parse_and_pattern(out);
        }
    }

    fn parse_and_pattern(&mut self, out: &mut Vec<SyntaxElement>) {
        self.parse_unary_pattern(out);
        while self.at_kw("and") {
            self.bump_into(out);
            self.parse_unary_pattern(out);
        }
    }

    fn parse_unary_pattern(&mut self, out: &mut Vec<SyntaxElement>) {
        if self.at_kw("not") {
            self.bump_into(out);
            self.parse_unary_pattern(out);
            return;
        }
        // Relational pattern: `< 0`, `<= 10`, `> 5`, `>= 1`
        if self.at(SyntaxKind::Operator)
            && matches!(self.current_text(), "<" | "<=" | ">" | ">=")
        {
            self.bump_into(out);
            // The operand is a shift expression: `>= 1L << 30`.
            out.push(self.parse_expr_bp(21));
            return;
        }
        self.parse_primary_pattern(out);
    }

    fn parse_primary_pattern(&mut self, out: &mut Vec<SyntaxElement>) {
        // List pattern (C# 11): `[1, > 2, .. var rest]`
        if self.at(SyntaxKind::OpenBracket) {
            self.bump_into(out); // [
            while !self.at_eof() && !self.at(SyntaxKind::CloseBracket) {
                let before = self.steps;
                if self.at_text("..") {
                    self.bump_into(out);
                    if !self.at(SyntaxKind::Comma) && !self.at(SyntaxKind::CloseBracket) {
                        self.parse_nested_pattern(out);
                    }
                } else {
                    self.parse_nested_pattern(out);
                }
                if self.at(SyntaxKind::Comma) {
                    self.bump_into(out);
                } else if !self.at(SyntaxKind::CloseBracket) {
                    if self.steps == before {
                        self.bump_into(out);
                    } else {
                        break;
                    }
                }
            }
            self.expect_kind(SyntaxKind::CloseBracket, "expected ']' in list pattern", out);
            // Optional designation after list pattern: `[1, 2] list`
            if self.at_designation() {
                self.bump_into(out);
            }
            return;
        }

        // Property pattern: `{ Prop: pattern, Nested.Prop: > 0 } designation`
        if self.at(SyntaxKind::OpenBrace) {
            self.parse_property_pattern_clause(out);
            if self.at_designation() {
                self.bump_into(out);
            }
            return;
        }

        // Array of tuples type pattern: `(string?, string?)[] pairs`
        if self.at(SyntaxKind::OpenParen)
            && self
                .scan_type_lookahead_ex(0, true)
                .is_some_and(|after| after > 0 && self.at_n(after - 1, SyntaxKind::CloseBracket))
        {
            out.push(self.parse_type_in_expr());
            if self.at_designation() {
                self.bump_into(out);
            }
            return;
        }

        // Parenthesized or positional pattern: `(pattern)` or `(a: 1, b: > 2)`
        if self.at(SyntaxKind::OpenParen) && !self.pattern_starts_with_cast() {
            self.parse_positional_or_paren_pattern(out);
            if self.at(SyntaxKind::OpenBrace) {
                self.parse_property_pattern_clause(out);
            }
            if self.at_designation() {
                self.bump_into(out);
            }
            return;
        }

        // Discard pattern: `_`
        if self.at_text("_") && !self.at_n(1, SyntaxKind::Dot) {
            self.bump_into(out);
            return;
        }

        // `var x` or `var (a, b)` pattern
        if self.at_kw("var") {
            self.bump_into(out);
            if self.at(SyntaxKind::OpenParen) {
                self.parse_positional_or_paren_pattern(out);
            } else if self.at_ident_like() {
                self.bump_into(out);
            }
            return;
        }

        // Type / recursive / declaration pattern: `Type`, `Type x`, `Type (a, b) { P: 1 } x`
        if self.looks_like_type_pattern() {
            let ty = self.parse_type_in_expr();
            out.push(ty);
            if self.at(SyntaxKind::OpenParen) {
                self.parse_positional_or_paren_pattern(out);
            }
            if self.at(SyntaxKind::OpenBrace) {
                self.parse_property_pattern_clause(out);
            }
            if self.at_designation() {
                self.bump_into(out);
            }
            return;
        }

        // Constant expression pattern (stops before `and`/`or`/`when`/`=>`/`:`)
        out.push(self.parse_expr_bp(self.pattern_min_bp));
    }

    /// Whether the current token is a pattern designation (`Type name`). Words that
    /// usually continue a pattern (`when`, `not`, `and`, `or`) are designations when nothing
    /// but punctuation follows them: `is bool when)`, `case NotNode not:`.
    fn at_designation(&self) -> bool {
        self.at_ident_like()
            && (!self.is_pattern_stop_keyword() || self.stop_word_is_designation(0))
    }

    fn stop_word_is_designation(&self, n: usize) -> bool {
        self.peek(n + 1).is_some_and(|t| {
            matches!(
                t.kind,
                SyntaxKind::CloseParen
                    | SyntaxKind::Comma
                    | SyntaxKind::Semicolon
                    | SyntaxKind::Colon
                    | SyntaxKind::CloseBracket
                    | SyntaxKind::CloseBrace
            ) || matches!(t.text.as_str(), "&&" | "||" | "=>" | "?")
        })
    }

    fn is_pattern_stop_keyword(&self) -> bool {
        self.is_pattern_stop_text(self.current_text())
    }

    fn is_pattern_stop_text(&self, text: &str) -> bool {
        matches!(text, "and" | "or" | "when" | "not")
            || (self.in_query > 0
                && matches!(
                    text,
                    "from"
                        | "where"
                        | "let"
                        | "join"
                        | "orderby"
                        | "group"
                        | "select"
                        | "into"
                        | "on"
                        | "equals"
                        | "by"
                        | "ascending"
                        | "descending"
                ))
    }

    fn looks_like_type_pattern(&self) -> bool {
        if self.is_predefined_type_at(0) {
            // `int.MaxValue` is a constant expression, not a type pattern
            return !self.at_n(1, SyntaxKind::Dot);
        }
        let Some(after_ty) = self.scan_type_lookahead_ex(0, true) else {
            return false;
        };
        // Followed by designation `Foo x`, positional `Foo(...)`, or property `Foo { ... }`
        let next = self.peek(after_ty);
        if let Some(tok) = next {
            if tok.kind == SyntaxKind::OpenBrace || tok.kind == SyntaxKind::OpenParen {
                return true;
            }
            if matches!(tok.kind, SyntaxKind::Identifier | SyntaxKind::ContextualKeyword)
                && (!self.is_pattern_stop_text(tok.text.as_str())
                    || self.stop_word_is_designation(after_ty))
            {
                return true;
            }
        }
        // Generic/array/nullable types like `List<int>` or `int[]` are clearly type patterns
        self.peek(after_ty.saturating_sub(1))
            .is_some_and(|t| matches!(t.text.as_str(), ">" | ">>" | "]" | "?"))
    }

    fn parse_property_pattern_clause(&mut self, out: &mut Vec<SyntaxElement>) {
        self.expect_kind(SyntaxKind::OpenBrace, "expected '{'", out);
        while !self.at_eof() && !self.at(SyntaxKind::CloseBrace) {
            let before = self.steps;
            // Subpattern: `Prop.Sub: pattern`, or a pattern without a name (`{ M() }`):
            // Roslyn's `ParseSubpatternElement` parses a pattern whatever follows the `{`.
            if self.at_subpattern_name() {
                self.bump_into(out);
                while self.at(SyntaxKind::Dot) {
                    self.bump_into(out);
                    if self.at_ident_like() {
                        self.bump_into(out);
                    }
                }
            }
            if self.at(SyntaxKind::Colon) {
                self.bump_into(out);
                self.parse_nested_pattern(out);
            } else if self.steps == before
                && !self.at(SyntaxKind::Comma)
                && !self.at(SyntaxKind::CloseBrace)
            {
                self.parse_nested_pattern(out);
            }
            if self.at(SyntaxKind::Comma) {
                self.bump_into(out);
            } else if !self.at(SyntaxKind::CloseBrace) {
                if self.steps == before {
                    self.bump_into(out);
                } else {
                    break;
                }
            }
        }
        self.expect_kind(
            SyntaxKind::CloseBrace,
            "expected '}' to close property pattern",
            out,
        );
    }

    /// Whether a subpattern starts with a name and its `:` (`Prop:`, `A.B.C:`).
    fn at_subpattern_name(&self) -> bool {
        let mut n = 0;
        loop {
            if !self.at_n_ident_like(n) {
                return false;
            }
            n += 1;
            if self.at_n(n, SyntaxKind::Colon) {
                return true;
            }
            if !self.at_n(n, SyntaxKind::Dot) {
                return false;
            }
            n += 1;
        }
    }

    fn parse_positional_or_paren_pattern(&mut self, out: &mut Vec<SyntaxElement>) {
        self.expect_kind(SyntaxKind::OpenParen, "expected '('", out);
        while !self.at_eof() && !self.at(SyntaxKind::CloseParen) {
            let before = self.steps;
            if self.at_ident_like() && self.at_n(1, SyntaxKind::Colon) {
                self.bump_into(out);
                self.bump_into(out);
            }
            self.parse_nested_pattern(out);
            if self.at(SyntaxKind::Comma) {
                self.bump_into(out);
            } else if !self.at(SyntaxKind::CloseParen) {
                if self.steps == before {
                    self.bump_into(out);
                } else {
                    break;
                }
            }
        }
        self.expect_kind(SyntaxKind::CloseParen, "expected ')' in pattern", out);
    }

    // -------------------------------------------------------------------------
    // LINQ Query Expressions
    // -------------------------------------------------------------------------

    fn looks_like_query_expression(&self) -> bool {
        if !self.at_kw("from") {
            return false;
        }
        // `from ident in expr`
        if self.at_n_ident_like(1) && self.at_n_kw(2, "in") {
            return true;
        }
        // `from Type ident in expr`
        if let Some(after_ty) = self.scan_type_lookahead(1) {
            return self.at_n_ident_like(after_ty) && self.at_n_kw(after_ty + 1, "in");
        }
        false
    }

    fn parse_query_expression(&mut self) -> SyntaxNode {
        self.in_query += 1;
        let errors_before = self.errors.len();
        let mut children = Vec::new();
        children.push(SyntaxElement::Node(self.parse_from_clause()));

        // Whether the current query body has its `select` or `group` clause.
        let mut body_ended = false;
        loop {
            let before = self.steps;
            if self.at_kw("from") {
                children.push(SyntaxElement::Node(self.parse_from_clause()));
            } else if self.at_kw("let") {
                children.push(SyntaxElement::Node(self.parse_let_clause()));
            } else if self.at_kw("where") {
                children.push(SyntaxElement::Node(self.parse_where_clause()));
            } else if self.at_kw("join") {
                children.push(SyntaxElement::Node(self.parse_join_clause()));
            } else if self.at_kw("orderby") {
                children.push(SyntaxElement::Node(self.parse_orderby_clause()));
            } else if self.at_kw("select") || self.at_kw("group") {
                let clause = if self.at_kw("select") {
                    self.parse_select_clause()
                } else {
                    self.parse_group_clause()
                };
                children.push(SyntaxElement::Node(clause));
                body_ended = true;
                if self.at_kw("into") {
                    children.push(SyntaxElement::Node(self.parse_into_clause()));
                    body_ended = false;
                    continue;
                }
                break;
            } else {
                break;
            }
            if self.steps == before {
                break;
            }
        }
        if !body_ended {
            // Roslyn's `ParseQueryBody` ends a body without `select` or `group` with a
            // `SelectClause` of a missing `select` and a missing identifier.
            self.expected("expected 'select' or 'group' clause");
        }

        self.in_query -= 1;
        let node = SyntaxNode::new(SyntaxKind::QueryExpression, children);
        // A missing token reported at the token after the query is the query's last token.
        let end = self.current_range().start;
        if self.errors[errors_before..]
            .iter()
            .any(|e| e.recovery == Recovery::MissingToken && e.range.start == end)
        {
            node.with_missing_end()
        } else {
            node
        }
    }

    fn parse_from_clause(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("from", "expected 'from'", &mut children);
        if self.at_ident_like() && self.at_n_kw(1, "in") {
            self.bump_into(&mut children); // range var
        } else {
            let ty = self.parse_type();
            children.push(ty);
            if self.at_ident_like() {
                self.bump_into(&mut children);
            }
        }
        self.expect_text("in", "expected 'in' in from clause", &mut children);
        children.push(self.parse_expression());
        SyntaxNode::new(SyntaxKind::QueryClause, children)
    }

    fn parse_let_clause(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("let", "expected 'let'", &mut children);
        if self.at_ident_like() {
            self.bump_into(&mut children);
        }
        self.expect_text("=", "expected '=' in let clause", &mut children);
        children.push(self.parse_expression());
        SyntaxNode::new(SyntaxKind::QueryClause, children)
    }

    fn parse_where_clause(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("where", "expected 'where'", &mut children);
        children.push(self.parse_expression());
        SyntaxNode::new(SyntaxKind::QueryClause, children)
    }

    fn parse_join_clause(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("join", "expected 'join'", &mut children);
        if self.at_ident_like() && self.at_n_kw(1, "in") {
            self.bump_into(&mut children);
        } else {
            let ty = self.parse_type();
            children.push(ty);
            if self.at_ident_like() {
                self.bump_into(&mut children);
            }
        }
        self.expect_text("in", "expected 'in' in join clause", &mut children);
        children.push(self.parse_expression());
        self.expect_text("on", "expected 'on' in join clause", &mut children);
        children.push(self.parse_expression());
        self.expect_text("equals", "expected 'equals' in join clause", &mut children);
        children.push(self.parse_expression());
        if self.at_kw("into") {
            self.bump_into(&mut children);
            if self.at_ident_like() {
                self.bump_into(&mut children);
            }
        }
        SyntaxNode::new(SyntaxKind::QueryClause, children)
    }

    fn parse_orderby_clause(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("orderby", "expected 'orderby'", &mut children);
        loop {
            let before = self.steps;
            children.push(self.parse_expression());
            if self.at_kw("ascending") || self.at_kw("descending") {
                self.bump_into(&mut children);
            }
            if self.at(SyntaxKind::Comma) {
                self.bump_into(&mut children);
            } else {
                if self.steps == before {
                    break;
                }
                break;
            }
        }
        SyntaxNode::new(SyntaxKind::QueryClause, children)
    }

    fn parse_select_clause(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("select", "expected 'select'", &mut children);
        children.push(self.parse_expression());
        SyntaxNode::new(SyntaxKind::QueryClause, children)
    }

    fn parse_group_clause(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("group", "expected 'group'", &mut children);
        children.push(self.parse_expression());
        self.expect_text("by", "expected 'by' in group clause", &mut children);
        children.push(self.parse_expression());
        SyntaxNode::new(SyntaxKind::QueryClause, children)
    }

    /// Whether the current token is a query keyword, which Roslyn's `ParseIdentifierToken`
    /// never takes as an identifier (`into select ...` has a missing name).
    fn at_query_clause_keyword(&self) -> bool {
        matches!(
            self.current_text(),
            "from"
                | "where"
                | "let"
                | "join"
                | "orderby"
                | "group"
                | "select"
                | "into"
                | "on"
                | "equals"
                | "by"
                | "ascending"
                | "descending"
        )
    }

    fn parse_into_clause(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        self.expect_text("into", "expected 'into'", &mut children);
        if self.at_ident_like() && !self.at_query_clause_keyword() {
            self.bump_into(&mut children);
        } else {
            self.expected("expected identifier after 'into'");
        }
        SyntaxNode::new(SyntaxKind::QueryClause, children)
    }

    // -------------------------------------------------------------------------
    // Cast & expression lookahead helpers
    // -------------------------------------------------------------------------

    /// Implements C# spec §12.9.7 cast disambiguation for `(Type)expr`.
    fn looks_like_cast(&self) -> bool {
        self.scan_cast(false)
    }

    /// Roslyn's `ScanCast`: `(` type `)`, then a decision by what the type must be
    /// (`ScanTypeFlags`) and the token after `)`.
    fn scan_cast(&self, for_pattern: bool) -> bool {
        if !self.at(SyntaxKind::OpenParen) {
            return false;
        }
        let Some(after_ty) = self.scan_type_lookahead(1) else {
            return false;
        };
        if !self.at_n(after_ty, SyntaxKind::CloseParen) {
            return false;
        }
        let after_paren = after_ty + 1;
        let Some(next) = self.peek(after_paren) else {
            return false;
        };
        if !self.cast_operand_is_not_query_keyword(next) {
            return false;
        }
        match self.cast_type_shape(1, after_ty) {
            // Predefined, array, nullable, pointer and alias-qualified types are casts
            // whatever follows; in a pattern the tokens with unary and binary forms (and `..`)
            // are read as unary.
            CastTypeShape::Definite => {
                !for_pattern
                    || matches!(next.text.as_str(), "+" | "-" | "&" | "*" | "..")
                    || can_follow_cast(next)
            }
            // `(X<Y>)[...]` and `((A, B))[...]` cast a collection expression.
            CastTypeShape::GenericOrTuple => {
                next.kind == SyntaxKind::OpenBracket || can_follow_cast(next)
            }
            // `(A)[]` casts an empty collection expression; `(A)[1]` indexes `(A)`.
            CastTypeShape::Ambiguous => {
                (next.kind == SyntaxKind::OpenBracket
                    && self.at_n(after_paren + 1, SyntaxKind::CloseBracket))
                    || can_follow_cast(next)
            }
        }
    }

    /// What Roslyn's `ScanType` says of the type in `start..end` (`end` at the cast's `)`).
    fn cast_type_shape(&self, start: usize, end: usize) -> CastTypeShape {
        let last = self.peek(end.wrapping_sub(1)).map(|t| t.text.as_str());
        if matches!(last, Some("?" | "]" | "*"))
            || self.is_roslyn_predefined_type_at(start)
            || self.at_n_kw(start, "delegate")
        {
            return CastTypeShape::Definite;
        }
        // `A::B` (with type arguments or not, but no `.` after it): AliasQualifiedName.
        if self.at_n_text(start + 1, "::") {
            let mut depth = 0usize;
            let dotted = (start + 2..end).any(|k| {
                let text = self.peek(k).map_or("", |t| t.text.as_str());
                match text {
                    "<" => depth += 1,
                    ">" => depth = depth.saturating_sub(1),
                    ">>" => depth = depth.saturating_sub(2),
                    ">>>" => depth = depth.saturating_sub(3),
                    _ => {}
                }
                depth == 0 && matches!(text, "." | "::")
            });
            if !dotted {
                return CastTypeShape::Definite;
            }
        }
        // A type argument list followed by `)` is definitely one (GenericTypeOrMethod); so is
        // a tuple type.
        if matches!(last, Some(">" | ">>" | ">>>")) || self.at_n(start, SyntaxKind::OpenParen) {
            return CastTypeShape::GenericOrTuple;
        }
        CastTypeShape::Ambiguous
    }

    /// Roslyn's `SyntaxFacts.IsPredefinedType`: keywords only (`nint`, `dynamic` and `var`
    /// are identifiers to the parser).
    fn is_roslyn_predefined_type_at(&self, idx: usize) -> bool {
        self.is_predefined_type_at(idx)
            && !self
                .peek(idx)
                .is_some_and(|t| matches!(t.text.as_str(), "nint" | "nuint" | "dynamic" | "var"))
    }

    /// `IsCurrentTokenQueryKeywordInQuery`: a cast is not taken when the token after `)` is
    /// a query keyword inside a query (`where (x) select x`).
    fn cast_operand_is_not_query_keyword(&self, tok: &SyntaxToken) -> bool {
        tok.kind != SyntaxKind::ContextualKeyword
            || self.in_query == 0
            || !matches!(
                tok.text.as_str(),
                "from"
                    | "where"
                    | "join"
                    | "on"
                    | "equals"
                    | "into"
                    | "let"
                    | "orderby"
                    | "ascending"
                    | "descending"
                    | "select"
                    | "group"
                    | "by"
            )
            || self.token_after_is_dot(tok)
    }

    /// Whether the token following `tok` (which must be one of the lookahead tokens) is `.`.
    fn token_after_is_dot(&self, tok: &SyntaxToken) -> bool {
        let position = self
            .tokens
            .iter()
            .position(|t| std::ptr::eq(t, tok));
        position.is_some_and(|i| self.at_n(i + 1, SyntaxKind::Dot))
    }

    fn can_start_expression(&self) -> bool {
        self.can_start_expression_at(0)
    }

    fn can_start_expression_at(&self, idx: usize) -> bool {
        let Some(tok) = self.peek(idx) else {
            return false;
        };
        match tok.kind {
            SyntaxKind::Identifier
            | SyntaxKind::ContextualKeyword
            | SyntaxKind::NumericLiteral
            | SyntaxKind::StringLiteral
            | SyntaxKind::CharLiteral
            | SyntaxKind::OpenParen
            | SyntaxKind::OpenBracket => true,
            SyntaxKind::Keyword => !matches!(
                tok.text.as_str(),
                "case" | "else" | "catch" | "finally" | "in" | "as" | "is"
            ),
            SyntaxKind::Operator => matches!(
                tok.text.as_str(),
                "+" | "-" | "!" | "~" | "++" | "--" | "^" | "&" | "*" | ".."
            ),
            _ => false,
        }
    }

    /// Disambiguates `?` after a type in `is`/`as` expressions: returns `true` when `?`
    /// begins a ternary conditional (`x is Foo ? a : b`) rather than a `NullableType`.
    /// At `?[` (or `?` then `[`): whether the `?` starts a conditional expression whose
    /// when-true part is a collection expression (`c ? [1] : [2]`) rather than a conditional
    /// element access (`x?[1]`). Roslyn's `isStartOfElementBindingExpression` parses what
    /// follows the `?` as a conditional's when-true part and takes the `?` for a conditional
    /// if a `:` comes next. When that leaves an enclosing conditional without its `:`
    /// (`a ? b?[c] : d`), `consumeConditionalExpression` parses it again as an element access
    /// (`containsTernaryCollectionToReinterpret`): the `:` must be one more than those the
    /// enclosing conditionals still need.
    fn question_bracket_is_ternary(&self) -> bool {
        let joined = self.at_text("?[");
        let mut needed = self.ternary_pending + 1;
        let mut i = 1;
        let mut paren_depth = 0usize;
        let mut bracket_depth = usize::from(joined);
        let mut brace_depth = 0usize;
        let mut ternary_depth = 0usize;
        while let Some(tok) = self.peek(i) {
            let top = paren_depth == 0 && bracket_depth == 0 && brace_depth == 0;
            match tok.kind {
                SyntaxKind::Eof => return false,
                SyntaxKind::OpenParen => paren_depth += 1,
                SyntaxKind::OpenBracket => bracket_depth += 1,
                SyntaxKind::OpenBrace => brace_depth += 1,
                SyntaxKind::CloseParen if paren_depth == 0 => return false,
                SyntaxKind::CloseBracket if bracket_depth == 0 => return false,
                SyntaxKind::CloseBrace if brace_depth == 0 => return false,
                SyntaxKind::CloseParen => paren_depth -= 1,
                SyntaxKind::CloseBracket => bracket_depth -= 1,
                SyntaxKind::CloseBrace => brace_depth -= 1,
                SyntaxKind::Semicolon | SyntaxKind::Comma if top => return false,
                SyntaxKind::Colon if top => {
                    if ternary_depth > 0 {
                        ternary_depth -= 1;
                    } else {
                        needed -= 1;
                        if needed == 0 {
                            return true;
                        }
                    }
                }
                SyntaxKind::Operator if tok.text == "?[" => bracket_depth += 1,
                SyntaxKind::Operator
                    if tok.text == "?" && top && self.can_start_expression_at(i + 1) =>
                {
                    ternary_depth += 1;
                }
                _ => {}
            }
            i += 1;
        }
        false
    }

    fn question_starts_ternary(&self, start: usize) -> bool {
        if !self.at_n_text(start, "?") {
            return false;
        }
        let Some(next) = self.peek(start + 1) else {
            return false;
        };
        if matches!(next.text.as_str(), "when" | "and" | "or") {
            return false;
        }
        if !self.can_start_expression_at(start + 1) {
            return false;
        }

        let mut i = start + 1;
        let mut paren_depth = 0usize;
        let mut bracket_depth = 0usize;
        let mut brace_depth = 0usize;
        let mut ternary_depth = 0usize;

        while let Some(tok) = self.peek(i) {
            match tok.kind {
                SyntaxKind::Eof => return false,
                SyntaxKind::OpenParen => paren_depth += 1,
                SyntaxKind::CloseParen => {
                    if paren_depth == 0 {
                        return false;
                    }
                    paren_depth -= 1;
                }
                SyntaxKind::OpenBracket => bracket_depth += 1,
                SyntaxKind::CloseBracket => {
                    if bracket_depth == 0 {
                        return false;
                    }
                    bracket_depth -= 1;
                }
                SyntaxKind::OpenBrace => brace_depth += 1,
                SyntaxKind::CloseBrace => {
                    if brace_depth == 0 {
                        return false;
                    }
                    brace_depth -= 1;
                }
                SyntaxKind::Semicolon | SyntaxKind::Comma
                    if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 =>
                {
                    return false;
                }
                SyntaxKind::Colon
                    if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 =>
                {
                    if ternary_depth == 0 {
                        return true;
                    }
                    ternary_depth -= 1;
                }
                SyntaxKind::Operator if tok.text == "?[" => {
                    bracket_depth += 1;
                }
                SyntaxKind::Operator
                    if tok.text == "?"
                        && paren_depth == 0
                        && bracket_depth == 0
                        && brace_depth == 0
                        && self.can_start_expression_at(i + 1) =>
                {
                    ternary_depth += 1;
                }
                _ => {}
            }
            i += 1;
        }
        false
    }

    /// Returns `true` if the token at `idx` begins inside an `#else` or `#elif` branch
    /// of a surrounding `#if` directive (and is not already closed by `#endif` in its own
    /// leading trivia).
    fn token_starts_else_or_elif_branch(&self, idx: usize) -> bool {
        let Some(tok) = self.peek(idx) else {
            return false;
        };
        let mut depth = 0isize;
        let mut in_alt = false;
        for tr in &tok.leading_trivia {
            if tr.kind != SyntaxKind::PreprocessorDirective {
                continue;
            }
            match preprocessor_directive_name(&tr.text) {
                "if" => depth += 1,
                "endif" => {
                    if in_alt && depth == 0 {
                        in_alt = false;
                    } else {
                        depth -= 1;
                    }
                }
                "else" | "elif" if !in_alt && depth <= 0 => {
                    in_alt = true;
                    depth = 0;
                }
                _ => {}
            }
        }
        in_alt
    }

    /// Consumes tokens belonging to an alternate `#else`/`#elif` preprocessor branch up to
    /// (but not including) the token whose leading trivia closes the branch with `#endif`.
    fn consume_preprocessor_alt_branch(&mut self, out: &mut Vec<SyntaxElement>) {
        let node = self.consume_preprocessor_alt_branch_node();
        out.push(SyntaxElement::Node(node));
    }

    fn consume_preprocessor_alt_branch_node(&mut self) -> SyntaxNode {
        let mut children = Vec::new();
        let Some(first) = self.bump() else {
            return SyntaxNode::new(SyntaxKind::TokenTree, children);
        };

        // Compute the relative `#if` nesting depth after `first`'s leading trivia.
        let mut alt_depth = 0isize;
        let mut in_alt = false;
        for tr in &first.leading_trivia {
            if tr.kind != SyntaxKind::PreprocessorDirective {
                continue;
            }
            match preprocessor_directive_name(&tr.text) {
                "if" => alt_depth += 1,
                "endif" => {
                    if in_alt && alt_depth == 0 {
                        in_alt = false;
                    } else {
                        alt_depth -= 1;
                    }
                }
                "else" | "elif" if !in_alt && alt_depth <= 0 => {
                    in_alt = true;
                    alt_depth = 0;
                }
                _ => {}
            }
        }
        children.push(SyntaxElement::Token(first));

        while !self.at_eof() {
            let Some(next) = self.peek(0) else {
                break;
            };
            let mut d = alt_depth;
            let mut closed = false;
            for tr in &next.leading_trivia {
                if tr.kind != SyntaxKind::PreprocessorDirective {
                    continue;
                }
                match preprocessor_directive_name(&tr.text) {
                    "if" => d += 1,
                    "endif" => {
                        if d == 0 {
                            closed = true;
                            break;
                        }
                        d -= 1;
                    }
                    "else" | "elif" if d == 0 => {
                        d = 0;
                    }
                    _ => {}
                }
            }
            if closed {
                break;
            }
            alt_depth = d;
            self.bump_into(&mut children);
        }

        SyntaxNode::new(SyntaxKind::TokenTree, children)
    }

    /// Returns `true` if the current position looks like the start of a complete type
    /// member declaration (as opposed to an `#else` alternate expression body like `=> false;`,
    /// `null;`, or `Guid.NewGuid().ToString();`).
    fn looks_like_type_member_start(&self) -> bool {
        let mut idx = self.skip_attributes_lookahead(0);
        let had_attrs = idx > 0;
        let mut mod_count = 0usize;
        let mut only_new = true;
        while self.is_member_modifier_at(idx) {
            if !self.at_n_kw(idx, "new") {
                only_new = false;
            }
            mod_count += 1;
            idx += 1;
        }
        let had_new_only = !had_attrs && mod_count == 1 && only_new;

        if self.is_type_decl_keyword_at(idx)
            || (mod_count == 0 && self.looks_like_extension_declaration_at(idx))
            || self.at_n_text(idx, "~")
            || self.at_n_kw(idx, "event")
            || ((self.at_n_kw(idx, "implicit") || self.at_n_kw(idx, "explicit"))
                && (self.at_n_kw(idx + 1, "operator")
                    || self.explicit_interface_operator_at(idx + 1)))
        {
            return true;
        }

        // Constructor: `Ident(...) { | => | : | ;` (cannot have bare `new` modifier)
        if !had_new_only
            && self.at_n_ident_like(idx)
            && self.at_n(idx + 1, SyntaxKind::OpenParen)
            && let Some(after_paren) =
                self.scan_balanced_delim(idx + 1, SyntaxKind::OpenParen, SyntaxKind::CloseParen)
            && (self.at_n(after_paren, SyntaxKind::OpenBrace)
                || self.at_n_text(after_paren, "=>")
                || self.at_n(after_paren, SyntaxKind::Colon)
                || self.at_n(after_paren, SyntaxKind::Semicolon))
        {
            return true;
        }

        // Member starting with a return/field type followed by member name, `operator`, or `this[`
        if let Some(after_ty) = self.scan_type_lookahead(idx)
            && (self.at_n_kw(after_ty, "operator")
                || (self.at_n_kw(after_ty, "checked") && self.at_n_kw(after_ty + 1, "operator"))
                || (self.at_n_kw(after_ty, "this") && self.at_n(after_ty + 1, SyntaxKind::OpenBracket))
                || self.at_n_ident_like(after_ty))
        {
            return true;
        }

        false
    }
}

/// The kinds of `ScanTypeFlags` that `ScanCast` tells apart.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CastTypeShape {
    /// MustBeType, NullableType, PointerOrMultiplication or AliasQualifiedName.
    Definite,
    /// GenericTypeOrMethod or TupleType.
    GenericOrTuple,
    /// NonGenericTypeOrExpression (or GenericTypeOrExpression).
    Ambiguous,
}

/// Roslyn's `CanFollowCast`: whether `tok`, after `(X)` with an ambiguous `X`, makes it a
/// cast. Binary and postfix operators, closers and separators do not (`(x)--`, `(a)+b`).
fn can_follow_cast(tok: &SyntaxToken) -> bool {
    match tok.kind {
        SyntaxKind::Semicolon
        | SyntaxKind::CloseParen
        | SyntaxKind::CloseBracket
        | SyntaxKind::OpenBracket
        | SyntaxKind::OpenBrace
        | SyntaxKind::CloseBrace
        | SyntaxKind::Comma
        | SyntaxKind::Colon
        | SyntaxKind::Dot
        | SyntaxKind::Eof => false,
        SyntaxKind::Keyword => !matches!(tok.text.as_str(), "as" | "is" | "switch"),
        SyntaxKind::Operator => !matches!(
            tok.text.as_str(),
            "=" | "+="
                | "-="
                | "*="
                | "/="
                | "%="
                | "&="
                | "^="
                | "|="
                | "<<="
                | ">>="
                | ">>>="
                | "?"
                | "?."
                | "?["
                | "||"
                | "&&"
                | "|"
                | "^"
                | "&"
                | "=="
                | "!="
                | "<"
                | "<="
                | ">"
                | ">="
                | "??="
                | "<<"
                | ">>"
                | ">>>"
                | "+"
                | "-"
                | "*"
                | "/"
                | "%"
                | "++"
                | "--"
                | "->"
                | "??"
                | "=>"
                // Roslyn lexes `..` as two `.` tokens here.
                | ".."
        ),
        _ => true,
    }
}

fn preprocessor_directive_name(text: &str) -> &str {
    let trimmed = text.trim_start().strip_prefix('#').unwrap_or(text).trim_start();
    trimmed
        .split(|c: char| !c.is_ascii_alphabetic())
        .next()
        .unwrap_or("")
}

/// What Roslyn's `ParseNamespaceBodyWorker` tracks for the incomplete members of a namespace
/// body.
#[derive(Default)]
struct NamespaceBody {
    /// A using directive or a member has been added (`seen > NamespaceParts.ExternAliases`).
    seen_past_extern_aliases: bool,
    /// A member, type or namespace has been added (`seen >= NamespaceParts.MembersAndStatements`).
    seen_members: bool,
    /// Incomplete members not added yet (`pendingIncompleteMembers`).
    pending: Vec<SyntaxElement>,
    /// `errors.len()` before the first pending member was parsed.
    pending_errors: usize,
}
