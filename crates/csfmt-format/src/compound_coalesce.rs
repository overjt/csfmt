//! `dotnet_style_prefer_compound_assignment` for `??=`, the `if` form (IDE0074):
//! `if (x == null) x = y;` -> `x ??= y;`.
//!
//! Roslyn's `CSharpUseCompoundCoalesceAssignmentDiagnosticAnalyzer.AnalyzeIfStatement`
//! reports an `if` (C# 8+) with no `else` whose body is one simple assignment
//! (`GetWhenTrueAssignment`) to the expression its condition tests for null
//! (`IsReferenceEqualsNullCheck`: `x == null` with a built-in `==` or `string`'s, `x is null`,
//! `object.ReferenceEquals(x, null)`), when that expression is side-effect free
//! (`UseCompoundAssignmentUtilities.IsSideEffectFree`: locals, parameters, fields, a
//! top-level property, through `this.`) and not a pointer.
//!
//! Those are semantic conditions. csfmt checks them with what the file declares: the
//! tested name must resolve to a local, parameter, field or property declared in the file
//! (in scope), and for `==` its declared type must be one whose `==` is known to be
//! built-in (see [`equality_is_built_in`]). Anything else is left as it is, as `dotnet
//! format style` may leave it.
//!
//! The fix (`CSharpUseCompoundCoalesceAssignmentCodeFixProvider`) replaces the `if` with
//! the body's statement, `=` becoming `??=` with its trivia. The statement takes the `if`'s
//! leading trivia, or, when its own leading trivia has a comment, both (the `if`'s first)
//! with `Formatter.Annotation`; it keeps its trailing trivia when that has a comment, else it
//! takes the `if`'s. Nothing else is formatted.

use csfmt_config::FormatOptions;
use csfmt_syntax::{SyntaxElement, SyntaxKind, SyntaxNode, SyntaxToken, TextRange};

use crate::TextEdit;
use crate::cst::{CstIndex, apply_edits, overlaps_any_error};

/// IDE0074's `if` form. The statements that take a comment from the body carry
/// `Formatter.Annotation`: they are formatted, as the code-fix cleanup does.
pub(crate) fn apply_compound_coalesce_if(source: &str, options: &FormatOptions) -> String {
    if options.prefer_compound_assignment != Some(true)
        || options.is_rule_disabled("IDE0074", Some("dotnet_style_prefer_compound_assignment"))
        || !options.language_at_least(80)
    {
        return source.to_string();
    }
    // The statements without a comment in the body's leading trivia are not formatted;
    // the others are, in a second pass.
    let (plain, _) = rewrite(source, options, false);
    let (annotated, ranges) = rewrite(&plain, options, true);
    if ranges.is_empty() {
        return annotated;
    }
    crate::code_style::format_fix(&annotated, options, &ranges, &[])
}

/// IDE0074's coalesce form: `x ?? (x = y)` -> `x ??= y`
/// (`CSharpUseCompoundCoalesceAssignmentDiagnosticAnalyzer.AnalyzeCoalesceExpression`).
///
/// The fix writes `(T)(x ??= y)`, `T` being the type of the original expression, and the
/// simplifier removes the cast unless it changes the type: for a nullable value type
/// (`int?` -> `int`) it stays, depending on the context, which needs binding; csfmt leaves
/// those. For a reference type the cast goes, and the parentheses go too where
/// `CanRemoveParentheses` allows it without operator precedence (`??=` has none in
/// `GetOperatorPrecedence`): an initializer, `return`, `=>`, an argument, a condition...
pub(crate) fn apply_compound_coalesce_expression(source: &str, options: &FormatOptions) -> String {
    if options.prefer_compound_assignment != Some(true)
        || options.is_rule_disabled("IDE0074", Some("dotnet_style_prefer_compound_assignment"))
        || !options.language_at_least(80)
    {
        return source.to_string();
    }
    let parsed = crate::parse_source(source, options);
    let root = parsed.syntax();
    let errors = parsed.errors();
    let cst = CstIndex::build(root);
    let binder = Binder { cst: &cst };

    let mut edits: Vec<TextEdit> = Vec::new();
    for (node_id, info) in cst.nodes.iter().enumerate() {
        if info.kind != SyntaxKind::BinaryExpression
            || info.in_error
            || info.has_error_descendant
            || info.in_preprocessor_token_tree
            || overlaps_any_error(info.node.trimmed_range(), errors)
        {
            continue;
        }
        let ch = info.node.children();
        if ch.len() != 3 || ch[1].as_token().is_none_or(|t| t.text != "??") {
            continue;
        }
        // `x ?? (y = z)`: the right side is a parenthesized simple assignment.
        let Some(paren) = ch[2].as_node().filter(|n| n.kind() == SyntaxKind::ParenthesizedExpression) else {
            continue;
        };
        let pch = paren.children();
        if pch.len() != 3 {
            continue;
        }
        let Some(assignment) = pch[1].as_node().filter(|n| n.kind() == SyntaxKind::AssignmentExpression) else {
            continue;
        };
        let ach = assignment.children();
        let Some(assign_op) = ach.get(1).and_then(SyntaxElement::as_token).filter(|t| t.text == "=") else {
            continue;
        };
        if ach.len() != 3 || token_texts(&ch[0]) != token_texts(&ach[0]) {
            continue;
        }
        if has_directive_inside(&cst, info.first_tok, info.last_tok) {
            continue;
        }
        let Some(target) = binder.resolve_target(&ch[0], node_id) else { continue };
        if !binder.is_reference_type(&target) {
            continue;
        }
        let (Some(first), Some(last)) = (info.node.first_token(), info.node.last_token()) else { continue };
        let Some(left_first) = first_token(&ach[0]) else { continue };
        let Some(right_last) = last_token(&ach[2]) else { continue };
        if edits.iter().any(|e| e.range.start < last.range.end && first.range.start < e.range.end) {
            continue;
        }
        let keep_parens = !binder.parentheses_removable(node_id);
        let mut text = String::new();
        if keep_parens {
            text.push('(');
        }
        text.push_str(&source[left_first.full_range().start..assign_op.range.start]);
        text.push_str("??=");
        text.push_str(&source[assign_op.range.end..right_last.full_range().end]);
        if keep_parens {
            text.push(')');
        }
        edits.push(TextEdit { range: TextRange::new(first.range.start, last.range.end), replacement: text });
    }
    apply_edits(source, edits)
}

fn first_token(element: &SyntaxElement) -> Option<&SyntaxToken> {
    match element {
        SyntaxElement::Token(t) => Some(t),
        SyntaxElement::Node(n) => n.first_token(),
    }
}

fn last_token(element: &SyntaxElement) -> Option<&SyntaxToken> {
    match element {
        SyntaxElement::Token(t) => Some(t),
        SyntaxElement::Node(n) => n.last_token(),
    }
}

/// How the `if` condition tests for null.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NullCheck {
    /// `x == null`: needs a built-in (or `string`) `==`.
    Equals,
    /// `x is null`.
    IsNull,
    /// `object.ReferenceEquals(x, null)` / `ReferenceEquals(null, x)`.
    ReferenceEquals,
}

/// Applies the fix to the candidates whose body has (`with_comments`) or has not a comment
/// in its leading trivia. Returns the text and, for `with_comments`, the ranges of the new
/// statements in it.
fn rewrite(source: &str, options: &FormatOptions, with_comments: bool) -> (String, Vec<(usize, usize)>) {
    let parsed = crate::parse_source(source, options);
    let root = parsed.syntax();
    let errors = parsed.errors();
    let cst = CstIndex::build(root);
    let binder = Binder { cst: &cst };

    let mut edits: Vec<TextEdit> = Vec::new();
    for (node_id, info) in cst.nodes.iter().enumerate() {
        if info.kind != SyntaxKind::IfStatement
            || info.in_error
            || info.has_error_descendant
            || info.in_preprocessor_token_tree
            || overlaps_any_error(info.node.trimmed_range(), errors)
        {
            continue;
        }
        let ch = info.node.children();
        // `if ( condition ) statement`, no `else`.
        if ch.len() != 5 || ch[4].as_node().is_none() {
            continue;
        }
        let Some(statement) = ch[4].as_node() else { continue };
        let Some(when_true) = when_true_statement(statement) else { continue };
        let Some((left, assign_op)) = simple_assignment_of(when_true) else { continue };
        let Some((tested, check)) = null_check(&ch[2]) else { continue };
        if token_texts(tested) != token_texts(left) {
            continue;
        }
        // Never drop a directive (Roslyn also refuses a conditional directive before the body).
        if has_directive_inside(&cst, info.first_tok, info.last_tok) {
            continue;
        }
        let (Some(first), Some(last)) = (when_true.first_token(), when_true.last_token()) else {
            continue;
        };
        let leading_comment = first.leading_trivia.iter().any(is_comment);
        if leading_comment != with_comments {
            continue;
        }
        if check == NullCheck::ReferenceEquals && !binder.is_object_reference_equals(&ch[2], node_id) {
            continue;
        }
        let Some(target) = binder.resolve_target(tested, node_id) else { continue };
        if target.is_pointer() {
            continue;
        }
        if check == NullCheck::Equals && !binder.equality_is_built_in(&target) {
            continue;
        }

        let (Some(if_first), Some(if_last)) = (info.node.first_token(), info.node.last_token()) else {
            continue;
        };
        if edits.iter().any(|e| e.range.start < if_last.full_range().end && if_first.range.start < e.range.end) {
            continue;
        }
        let mut text = String::new();
        if leading_comment {
            text.extend(first.leading_trivia.iter().map(|t| t.text.as_str()));
        }
        text.push_str(&source[first.range.start..assign_op.range.start]);
        text.push_str("??=");
        text.push_str(&source[assign_op.range.end..last.range.end]);
        let trailing = if last.trailing_trivia.iter().any(is_comment) { last } else { if_last };
        text.extend(trailing.trailing_trivia.iter().map(|t| t.text.as_str()));
        edits.push(TextEdit { range: TextRange::new(if_first.range.start, if_last.full_range().end), replacement: text });
    }

    // The ranges of the new statements, in the new text.
    let mut ranges = Vec::new();
    if with_comments {
        let mut sorted: Vec<&TextEdit> = edits.iter().collect();
        sorted.sort_by_key(|e| e.range.start);
        let mut delta: isize = 0;
        for e in sorted {
            let start = (e.range.start as isize + delta) as usize;
            ranges.push((start, start + e.replacement.len()));
            delta += e.replacement.len() as isize - (e.range.end - e.range.start) as isize;
        }
    }
    (apply_edits(source, edits), ranges)
}

/// A directive (or disabled text) in the trivia between the tokens `first..last` (the
/// leading trivia of the first token and the trailing trivia of the last one stay).
pub(crate) fn has_directive_inside(cst: &CstIndex<'_>, first: usize, last: usize) -> bool {
    (first..last).any(|i| {
        let t = cst.tokens[i].token;
        let leading = if i > first { &t.leading_trivia[..] } else { &[] };
        let trailing = if i + 1 < last { &t.trailing_trivia[..] } else { &[] };
        leading
            .iter()
            .chain(trailing)
            .any(|tr| matches!(tr.kind, SyntaxKind::PreprocessorDirective | SyntaxKind::DisabledText))
    })
}

/// IDE0054's target `element` at node `use_id` is known not to be side effect free
/// (`IsSideEffectFree`): the file declares it, or a qualifier under the top level, as an
/// event, a method or (under the top level) a property, or a qualifier is `dynamic`.
pub(crate) fn is_known_side_effecting_target(cst: &CstIndex<'_>, element: &SyntaxElement, use_id: usize) -> bool {
    Binder { cst }.rejects_side_effect_free(element, use_id, true)
}

fn is_comment(t: &csfmt_syntax::SyntaxTrivia) -> bool {
    matches!(t.kind, SyntaxKind::SingleLineComment | SyntaxKind::MultiLineComment | SyntaxKind::XmlDocComment)
}

/// `GetWhenTrueAssignment`: a block's only statement, or the embedded statement.
fn when_true_statement(statement: &SyntaxNode) -> Option<&SyntaxNode> {
    if statement.kind() != SyntaxKind::Block {
        return Some(statement);
    }
    let mut inner = statement.child_nodes();
    let only = inner.next()?;
    inner.next().is_none().then_some(only)
}

/// `x = y;`: the assignment's left side and its `=`.
fn simple_assignment_of(statement: &SyntaxNode) -> Option<(&SyntaxElement, &SyntaxToken)> {
    if statement.kind() != SyntaxKind::ExpressionStatement {
        return None;
    }
    let assignment = statement.children().first()?.as_node()?;
    if assignment.kind() != SyntaxKind::AssignmentExpression {
        return None;
    }
    let ch = assignment.children();
    let op = ch.get(1)?.as_token()?;
    (ch.len() == 3 && op.text == "=").then(|| (&ch[0], op))
}

fn is_null(element: &SyntaxElement) -> bool {
    element.as_token().is_some_and(|t| t.is_keyword("null"))
}

/// `IsReferenceEqualsNullCheck`, syntactically: the tested expression and the form.
fn null_check(condition: &SyntaxElement) -> Option<(&SyntaxElement, NullCheck)> {
    let node = condition.as_node()?;
    let ch = node.children();
    match node.kind() {
        SyntaxKind::BinaryExpression if ch.len() == 3 && is_null(&ch[2]) => match ch[1].as_token()?.text.as_str() {
            "==" => Some((&ch[0], NullCheck::Equals)),
            "is" => Some((&ch[0], NullCheck::IsNull)),
            _ => None,
        },
        SyntaxKind::InvocationExpression if ch.len() == 2 => {
            let args = ch[1].as_node()?;
            if args.kind() != SyntaxKind::ArgumentList {
                return None;
            }
            let list: Vec<&SyntaxNode> = args.child_nodes().filter(|n| n.kind() == SyntaxKind::Argument).collect();
            if list.len() != 2 {
                return None;
            }
            fn value(a: &SyntaxNode) -> Option<&SyntaxElement> {
                let c = a.children();
                (c.len() == 1).then(|| &c[0])
            }
            let (a0, a1) = (value(list[0])?, value(list[1])?);
            let tested = if is_null(a0) {
                a1
            } else if is_null(a1) {
                a0
            } else {
                return None;
            };
            Some((tested, NullCheck::ReferenceEquals))
        }
        _ => None,
    }
}

/// The token texts of `element`, without trivia (`AreEquivalent`).
fn token_texts(element: &SyntaxElement) -> Vec<&str> {
    match element {
        SyntaxElement::Token(t) => vec![t.text.as_str()],
        SyntaxElement::Node(n) => n.tokens().map(|t| t.text.as_str()).collect(),
    }
}

// =============================================================================
// A file-local binder: just enough to tell what a simple name or `a.b` refers to.
// =============================================================================

/// What a name was resolved to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SymbolKind {
    Local,
    Parameter,
    Field,
    Property,
    Event,
    Method,
    Type,
}

/// A resolved expression: its symbol kind and declared type, where the type's own names
/// are looked up from `scope` (for type parameters).
#[derive(Clone, Copy)]
struct Resolved<'a> {
    kind: SymbolKind,
    ty: Option<TypeRef<'a>>,
}

#[derive(Clone, Copy)]
enum TypeRef<'a> {
    /// A type written in the source, with the node it is declared in.
    Syntax(&'a SyntaxElement, usize),
    /// A type declared in the file (a nested or same-file type used as a qualifier).
    Declared(usize),
    /// `string`, from a literal initializer of `var`.
    String,
    /// An array, from an array-creation initializer of `var`.
    Array,
}

impl Resolved<'_> {
    fn is_pointer(&self) -> bool {
        matches!(self.ty, Some(TypeRef::Syntax(e, _)) if token_texts(e).last() == Some(&"*"))
    }
}

struct Binder<'c, 'a> {
    cst: &'c CstIndex<'a>,
}

fn is_type_declaration(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::ClassDeclaration
            | SyntaxKind::StructDeclaration
            | SyntaxKind::UnionDeclaration
            | SyntaxKind::RecordDeclaration
            | SyntaxKind::InterfaceDeclaration
    )
}

/// A child of the compilation unit that is a top-level statement (or a local function of
/// them, which parses as a method).
fn is_top_level_statement(kind: SyntaxKind) -> bool {
    kind.is_statement() || kind == SyntaxKind::MethodDeclaration
}

/// Predefined type keywords.
fn is_predefined_type(text: &str) -> bool {
    matches!(
        text,
        "bool"
            | "byte"
            | "sbyte"
            | "char"
            | "decimal"
            | "double"
            | "float"
            | "int"
            | "uint"
            | "long"
            | "ulong"
            | "short"
            | "ushort"
            | "object"
            | "string"
            | "nint"
            | "nuint"
            | "dynamic"
    )
}

/// Modifiers before a declaration's type.
fn is_declaration_modifier(text: &str) -> bool {
    matches!(
        text,
        "public"
            | "private"
            | "protected"
            | "internal"
            | "static"
            | "readonly"
            | "const"
            | "volatile"
            | "new"
            | "unsafe"
            | "required"
            | "ref"
            | "out"
            | "in"
            | "params"
            | "this"
            | "scoped"
            | "using"
            | "await"
            | "fixed"
            | "file"
            | "extern"
    )
}

impl<'c, 'a> Binder<'c, 'a> {
    fn node(&self, id: usize) -> &'a SyntaxNode {
        self.cst.nodes[id].node
    }

    fn parent(&self, id: usize) -> Option<usize> {
        self.cst.nodes[id].parent
    }

    fn contains(&self, outer: usize, inner_start: usize) -> bool {
        let r = self.node(outer).trimmed_range();
        r.start <= inner_start && inner_start < r.end
    }

    fn significant(&self, idx: usize) -> Option<&'a SyntaxToken> {
        self.cst.tokens.get(idx).map(|t| t.token)
    }

    /// The member declaration (a direct member of a type) that contains node `id`, or the
    /// compilation unit for a node in the top-level statements (the program's `Main`).
    fn top_member(&self, id: usize) -> Option<usize> {
        let mut cur = id;
        loop {
            let parent = self.parent(cur)?;
            if is_type_declaration(self.cst.nodes[parent].kind) {
                return Some(cur);
            }
            match self.cst.nodes[parent].kind {
                SyntaxKind::CompilationUnit => return is_top_level_statement(self.cst.nodes[cur].kind).then_some(parent),
                SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration => return None,
                _ => {}
            }
            cur = parent;
        }
    }

    /// The expression `element` at node `use_id`, if it is side effect free
    /// (`IsSideEffectFree`), with its declared type.
    fn resolve_target(&self, element: &'a SyntaxElement, use_id: usize) -> Option<Resolved<'a>> {
        let resolved = self.resolve_expression(element, use_id)?;
        matches!(
            resolved.kind,
            SymbolKind::Local | SymbolKind::Parameter | SymbolKind::Field | SymbolKind::Property
        )
        .then_some(resolved)
    }

    /// Resolves a name, `this.name` or `qualifier.name` (the qualifier being a local,
    /// parameter, field or type: `IsSideEffectFree` rejects a property under the top level).
    fn resolve_expression(&self, element: &'a SyntaxElement, use_id: usize) -> Option<Resolved<'a>> {
        match element {
            SyntaxElement::Token(t) if t.kind == SyntaxKind::Identifier => self.resolve_name(&t.text, t.range.start, use_id),
            SyntaxElement::Token(t) if t.text == "field" => self.backing_field(use_id),
            SyntaxElement::Node(n) if n.kind() == SyntaxKind::MemberAccessExpression => {
                let c = n.children();
                if c.len() != 3 || c[1].as_token().is_none_or(|d| d.kind != SyntaxKind::Dot) {
                    return None;
                }
                let name = c[2].as_token().filter(|t| t.kind == SyntaxKind::Identifier)?;
                let type_id = match &c[0] {
                    SyntaxElement::Token(q) if q.is_keyword("this") => {
                        return self.resolve_member_in_enclosing_types(&name.text, use_id);
                    }
                    qualifier => {
                        let q = self.resolve_expression(qualifier, use_id)?;
                        if !matches!(
                            q.kind,
                            SymbolKind::Local | SymbolKind::Parameter | SymbolKind::Field | SymbolKind::Type
                        ) {
                            return None;
                        }
                        self.declared_type_of(q.ty?)?
                    }
                };
                let member = self.lookup_member(type_id, &name.text)?;
                matches!(member.kind, SymbolKind::Field | SymbolKind::Property).then_some(member)
            }
            _ => None,
        }
    }

    /// `field` in a property accessor (C# 14): the property's backing field, unless a member
    /// of the enclosing types is named `field`.
    fn backing_field(&self, use_id: usize) -> Option<Resolved<'a>> {
        let property = self.top_member(use_id)?;
        if self.cst.nodes[property].kind != SyntaxKind::PropertyDeclaration
            || self.resolve_member_in_enclosing_types("field", use_id).is_some()
        {
            return None;
        }
        let ty = self.first_type_element(property)?;
        Some(Resolved { kind: SymbolKind::Field, ty: Some(TypeRef::Syntax(ty, property)) })
    }

    /// The type declaration of the file that `ty` names (non-generic, by simple name).
    fn declared_type_of(&self, ty: TypeRef<'a>) -> Option<usize> {
        match ty {
            TypeRef::Declared(id) => Some(id),
            TypeRef::Syntax(e, _) => {
                // `Name` or `Name<...>`, declared once in the file with that many type
                // parameters (a partial type's other parts may be elsewhere).
                let texts = token_texts(e);
                if texts.len() > 1 && texts.get(1) != Some(&"<") {
                    return None;
                }
                let (name, arity) = simple_name_and_arity(&texts);
                let decls = self.type_declarations_named(name?);
                match decls.as_slice() {
                    [id] if !self.is_partial(*id) && self.type_parameter_count(*id) == arity => Some(*id),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn type_declarations_named(&self, name: &str) -> Vec<usize> {
        self.cst
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| {
                matches!(
                    n.kind,
                    SyntaxKind::ClassDeclaration
                        | SyntaxKind::StructDeclaration
                        | SyntaxKind::UnionDeclaration
                        | SyntaxKind::RecordDeclaration
                        | SyntaxKind::InterfaceDeclaration
                        | SyntaxKind::EnumDeclaration
                        | SyntaxKind::DelegateDeclaration
                ) && declared_type_name(n.node) == Some(name)
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn type_parameter_count(&self, type_id: usize) -> usize {
        self.node(type_id)
            .child_nodes()
            .find(|n| n.kind() == SyntaxKind::TypeParameterList)
            .map_or(0, |list| list.child_tokens().filter(|t| t.kind == SyntaxKind::Identifier).count())
    }

    fn is_partial(&self, type_id: usize) -> bool {
        self.node(type_id).child_tokens().any(|t| t.text == "partial")
    }

    fn has_base_list(&self, type_id: usize) -> bool {
        self.node(type_id).child_nodes().any(|n| n.kind() == SyntaxKind::BaseList)
    }

    /// A simple name used at `use_start` inside node `use_id`: a local or parameter of the
    /// enclosing member, else a member of an enclosing type.
    fn resolve_name(&self, name: &str, use_start: usize, use_id: usize) -> Option<Resolved<'a>> {
        let member = self.top_member(use_id)?;
        let mut in_scope: Vec<(usize, usize, Resolved<'a>)> = Vec::new();
        let info = &self.cst.nodes[member];
        for idx in info.first_tok..info.last_tok {
            let tok = self.cst.tokens[idx].token;
            if tok.kind == SyntaxKind::Identifier
                && tok.text == name
                && tok.range.start != use_start
                && let Some(decl) = self.local_declaration(idx, member)
                && self.contains(decl.0, use_start)
            {
                in_scope.push(decl);
            }
        }
        // The innermost scope wins (a lambda or static local function may shadow the outer
        // ones); a local of a scope that does not hold the use is another variable.
        let width = |scope: usize| {
            let r = self.node(scope).trimmed_range();
            r.end - r.start
        };
        let Some(innermost) = in_scope.iter().map(|d| width(d.0)).min() else {
            // `args` in top-level statements: the program's `string[]` parameter.
            if name == "args" && self.cst.nodes[member].kind == SyntaxKind::CompilationUnit {
                return Some(Resolved { kind: SymbolKind::Parameter, ty: Some(TypeRef::Array) });
            }
            return self.resolve_member_in_enclosing_types(name, use_id);
        };
        let mut nearest = in_scope.iter().filter(|d| width(d.0) == innermost);
        match (nearest.next(), nearest.next()) {
            (Some((_, decl_start, resolved)), None) if *decl_start < use_start => Some(*resolved),
            _ => None,
        }
    }

    /// When token `idx` (inside `member`) declares a local or parameter: its scope node, its
    /// start and what it is.
    fn local_declaration(&self, idx: usize, member: usize) -> Option<(usize, usize, Resolved<'a>)> {
        let tok = self.cst.tokens[idx].token;
        let parent = self.cst.tokens[idx].parent;
        if parent == member {
            // The member's own name, or a field declarator: a member, not a local.
            return None;
        }
        let parent_node = self.node(parent);
        let prev = idx.checked_sub(1).and_then(|i| self.significant(i));
        let next = self.significant(idx + 1);
        let next_text = next.map_or("", |t| t.text.as_str());
        let local = |kind, ty| Resolved { kind, ty };
        match parent_node.kind() {
            SyntaxKind::Parameter => {
                // Its scope: the method, local function, lambda, or type (primary constructor).
                let owner = self.parent(self.parent(parent)?)?;
                let ty = self.element_before(parent, tok).map(|e| TypeRef::Syntax(e, parent));
                return Some((owner, tok.range.start, local(SymbolKind::Parameter, ty)));
            }
            SyntaxKind::LambdaExpression if next_text == "=>" => {
                return Some((parent, tok.range.start, local(SymbolKind::Parameter, None)));
            }
            SyntaxKind::LocalFunctionStatement => {
                let scope = self.parent(parent)?;
                return Some((scope, 0, local(SymbolKind::Method, None)));
            }
            SyntaxKind::MemberAccessExpression
            | SyntaxKind::InvocationExpression
            | SyntaxKind::AssignmentExpression
            | SyntaxKind::ElementAccessExpression
            | SyntaxKind::ArgumentList
            | SyntaxKind::TypeArgumentList
            | SyntaxKind::GenericName
            | SyntaxKind::QualifiedName => return None,
            _ => {}
        }
        let prev_text = prev.map_or("", |t| t.text.as_str());
        let query = matches!(prev_text, "from" | "let" | "join" | "into");
        let type_end = prev.is_some_and(|p| self.ends_type(idx - 1, p));
        let multi = prev_text == ","
            && matches!(
                parent_node.kind(),
                SyntaxKind::LocalDeclarationStatement | SyntaxKind::ForStatement | SyntaxKind::UsingStatement | SyntaxKind::FixedStatement
            )
            && matches!(next_text, "=" | ";" | ",");
        let tuple = parent_node.kind() == SyntaxKind::TupleExpression && matches!(prev_text, "(" | ",") && {
            // `var (a, b) = ...`
            let first = self.cst.nodes[parent].first_tok;
            first.checked_sub(1).and_then(|i| self.significant(i)).is_some_and(|t| t.text == "var")
                || self.parent(parent).is_some_and(|p| self.cst.nodes[p].kind == SyntaxKind::TupleExpression)
                    && self.node(self.parent(parent).unwrap()).children().first().and_then(SyntaxElement::as_token).is_some_and(|t| t.text == "var")
        };
        let follows = matches!(next_text, "=" | ";" | "," | ")" | "in" | ":" | "when" | "&&" | "||" | "]" | "?" | "}");
        if !(query || multi || tuple || type_end && follows) {
            return None;
        }
        // Its scope: the statement that declares it, or the block around (locals, and
        // expression variables of an `if` / expression statement).
        let scope = match parent_node.kind() {
            SyntaxKind::ForStatement | SyntaxKind::ForEachStatement => parent,
            SyntaxKind::UsingStatement if !self.is_using_declaration(parent) => parent,
            SyntaxKind::CatchClause | SyntaxKind::FixedStatement | SyntaxKind::QueryExpression | SyntaxKind::QueryClause => parent,
            _ => self.enclosing_scope(parent),
        };
        let ty = if type_end && !multi && !query && !tuple {
            self.declared_type_before(parent, tok)
        } else if multi {
            self.first_type_element(parent).map(|e| TypeRef::Syntax(e, parent))
        } else {
            None
        };
        let ty = match ty {
            Some(TypeRef::Syntax(e, _)) if token_texts(e) == ["var"] => self.var_initializer_type(parent, tok),
            other => other,
        };
        Some((scope, tok.range.start, local(SymbolKind::Local, ty)))
    }

    /// `using var x = ...;` (a declaration, scoped to the block), not `using (...)`.
    fn is_using_declaration(&self, using_id: usize) -> bool {
        !matches!(self.node(using_id).children().get(1), Some(SyntaxElement::Token(t)) if t.text == "(")
    }

    /// The nearest block-like scope around node `id`.
    fn enclosing_scope(&self, id: usize) -> usize {
        let mut cur = id;
        while let Some(p) = self.parent(cur) {
            if matches!(
                self.cst.nodes[p].kind,
                SyntaxKind::Block
                    | SyntaxKind::SwitchSection
                    | SyntaxKind::LambdaExpression
                    | SyntaxKind::ArrowExpressionClause
                    | SyntaxKind::AccessorDeclaration
            ) || is_type_declaration(self.cst.nodes[p].kind)
            {
                return p;
            }
            cur = p;
        }
        cur
    }

    /// The token before `idx` ends a type: a name, a predefined type, `var`, or the `>`,
    /// `]`, `?`, `*` of a type.
    fn ends_type(&self, idx: usize, prev: &SyntaxToken) -> bool {
        let parent = self.cst.nodes[self.cst.tokens[idx].parent].kind;
        match prev.kind {
            SyntaxKind::Identifier => true,
            SyntaxKind::Keyword => is_predefined_type(&prev.text),
            SyntaxKind::ContextualKeyword => matches!(prev.text.as_str(), "var" | "dynamic" | "nint" | "nuint"),
            _ => match prev.text.as_str() {
                ">" => parent == SyntaxKind::TypeArgumentList,
                "]" => parent == SyntaxKind::ArrayType,
                "?" => parent == SyntaxKind::NullableType,
                ")" => parent == SyntaxKind::TupleType,
                _ => false,
            },
        }
    }

    /// The child element of `parent` just before `tok`, when it is a type.
    fn element_before(&self, parent: usize, tok: &SyntaxToken) -> Option<&'a SyntaxElement> {
        let ch = self.node(parent).children();
        let pos = ch.iter().position(|c| matches!(c, SyntaxElement::Token(t) if t.range == tok.range))?;
        let before = ch.get(pos.checked_sub(1)?)?;
        match before {
            SyntaxElement::Token(t) if t.kind == SyntaxKind::Identifier => Some(before),
            SyntaxElement::Token(t) if is_predefined_type(&t.text) || t.text == "var" => Some(before),
            SyntaxElement::Node(n)
                if matches!(
                    n.kind(),
                    SyntaxKind::GenericName
                        | SyntaxKind::QualifiedName
                        | SyntaxKind::ArrayType
                        | SyntaxKind::NullableType
                        | SyntaxKind::TupleType
                ) =>
            {
                Some(before)
            }
            _ => None,
        }
    }

    fn declared_type_before(&self, parent: usize, tok: &SyntaxToken) -> Option<TypeRef<'a>> {
        self.element_before(parent, tok).map(|e| TypeRef::Syntax(e, parent))
    }

    /// The first type element of a declaration node (after its modifiers).
    fn first_type_element(&self, parent: usize) -> Option<&'a SyntaxElement> {
        let ch = self.node(parent).children();
        let mut iter = ch.iter().skip_while(|c| match c {
            SyntaxElement::Token(t) => {
                is_declaration_modifier(&t.text) || matches!(t.text.as_str(), "for" | "foreach" | "using" | "fixed" | "(")
            }
            SyntaxElement::Node(n) => n.kind() == SyntaxKind::AttributeList,
        });
        let first = iter.next()?;
        match first {
            SyntaxElement::Token(t) if t.kind == SyntaxKind::Identifier || is_predefined_type(&t.text) || t.text == "var" => {
                Some(first)
            }
            SyntaxElement::Node(n)
                if matches!(
                    n.kind(),
                    SyntaxKind::GenericName
                        | SyntaxKind::QualifiedName
                        | SyntaxKind::ArrayType
                        | SyntaxKind::NullableType
                        | SyntaxKind::TupleType
                ) =>
            {
                Some(first)
            }
            _ => None,
        }
    }

    /// `var x = new T(...)` (T), `var x = "..."` (string), `var x = new T[...]` (array).
    fn var_initializer_type(&self, parent: usize, tok: &SyntaxToken) -> Option<TypeRef<'a>> {
        let ch = self.node(parent).children();
        let pos = ch.iter().position(|c| matches!(c, SyntaxElement::Token(t) if t.range == tok.range))?;
        if ch.get(pos + 1)?.as_token()?.text != "=" {
            return None;
        }
        match ch.get(pos + 2)? {
            SyntaxElement::Token(t) if t.kind == SyntaxKind::StringLiteral => Some(TypeRef::String),
            SyntaxElement::Node(n) if n.kind() == SyntaxKind::ArrayCreationExpression => Some(TypeRef::Array),
            SyntaxElement::Node(n) if n.kind() == SyntaxKind::ObjectCreationExpression => {
                let c = n.children();
                let ty = c.get(1)?;
                let ok = match ty {
                    SyntaxElement::Token(t) => t.kind == SyntaxKind::Identifier || is_predefined_type(&t.text),
                    SyntaxElement::Node(m) => matches!(m.kind(), SyntaxKind::GenericName | SyntaxKind::QualifiedName),
                };
                ok.then_some(TypeRef::Syntax(ty, parent))
            }
            _ => None,
        }
    }

    /// `name` as a member of the types around node `use_id`, innermost first. A type that
    /// may have the member elsewhere (another partial part, a base type) stops the search.
    fn resolve_member_in_enclosing_types(&self, name: &str, use_id: usize) -> Option<Resolved<'a>> {
        let mut cur = use_id;
        while let Some(p) = self.parent(cur) {
            if is_type_declaration(self.cst.nodes[p].kind) {
                if let Some(found) = self.lookup_member(p, name) {
                    return Some(found);
                }
                if self.is_partial(p) || self.has_base_list(p) {
                    return None;
                }
            }
            cur = p;
        }
        None
    }

    /// A member `name` declared directly in type declaration `type_id`.
    fn lookup_member(&self, type_id: usize, name: &str) -> Option<Resolved<'a>> {
        let type_node = self.node(type_id);
        for (child_index, child) in type_node.children().iter().enumerate() {
            let SyntaxElement::Node(n) = child else { continue };
            let child_id = self.child_node_id(type_id, child_index)?;
            match n.kind() {
                SyntaxKind::FieldDeclaration | SyntaxKind::EventDeclaration => {
                    let event = n.kind() == SyntaxKind::EventDeclaration;
                    for (i, c) in n.children().iter().enumerate() {
                        let Some(t) = c.as_token() else { continue };
                        if t.kind != SyntaxKind::Identifier || t.text != name {
                            continue;
                        }
                        let next = n.children().get(i + 1);
                        let declarator = match next {
                            Some(SyntaxElement::Token(x)) => matches!(x.text.as_str(), "," | ";" | "=" | "{"),
                            Some(SyntaxElement::Node(x)) => x.kind() == SyntaxKind::AccessorList,
                            None => false,
                        };
                        if !declarator {
                            continue;
                        }
                        if event {
                            return Some(Resolved { kind: SymbolKind::Event, ty: None });
                        }
                        let ty = self.first_type_element(child_id).map(|e| TypeRef::Syntax(e, child_id));
                        return Some(Resolved { kind: SymbolKind::Field, ty });
                    }
                }
                SyntaxKind::PropertyDeclaration => {
                    let ch = n.children();
                    let name_pos = ch.iter().position(|c| {
                        matches!(c, SyntaxElement::Node(x) if matches!(x.kind(), SyntaxKind::AccessorList | SyntaxKind::ArrowExpressionClause))
                    });
                    let Some(name_pos) = name_pos.and_then(|p| p.checked_sub(1)) else { continue };
                    if ch[name_pos].as_token().is_some_and(|t| t.text == name) {
                        // Ref-returning properties are not side-effect free.
                        if ch.iter().any(|c| c.as_token().is_some_and(|t| t.text == "ref")) {
                            return Some(Resolved { kind: SymbolKind::Method, ty: None });
                        }
                        // The type is just before the name.
                        let ty = name_pos.checked_sub(1).map(|p| &ch[p]).filter(|c| is_type_element(c));
                        let ty = ty.map(|e| TypeRef::Syntax(e, child_id));
                        return Some(Resolved { kind: SymbolKind::Property, ty });
                    }
                }
                SyntaxKind::MethodDeclaration => {
                    let ch = n.children();
                    let name_tok = ch.iter().position(|c| {
                        matches!(c, SyntaxElement::Node(x) if matches!(x.kind(), SyntaxKind::ParameterList | SyntaxKind::TypeParameterList))
                    });
                    if let Some(p) = name_tok.and_then(|p| p.checked_sub(1))
                        && ch[p].as_token().is_some_and(|t| t.text == name)
                    {
                        return Some(Resolved { kind: SymbolKind::Method, ty: None });
                    }
                }
                SyntaxKind::ClassDeclaration
                | SyntaxKind::StructDeclaration
                | SyntaxKind::UnionDeclaration
                | SyntaxKind::RecordDeclaration
                | SyntaxKind::InterfaceDeclaration
                | SyntaxKind::EnumDeclaration
                | SyntaxKind::DelegateDeclaration
                    if declared_type_name(n) == Some(name) =>
                {
                    return Some(Resolved { kind: SymbolKind::Type, ty: Some(TypeRef::Declared(child_id)) });
                }
                SyntaxKind::ParameterList => {
                    // A primary constructor parameter.
                    for p in n.child_nodes().filter(|p| p.kind() == SyntaxKind::Parameter) {
                        if p.child_tokens().last().is_some_and(|t| t.kind == SyntaxKind::Identifier && t.text == name) {
                            return Some(Resolved { kind: SymbolKind::Parameter, ty: None });
                        }
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// The node id of the `child_index`-th child of node `parent_id` (a node).
    fn child_node_id(&self, parent_id: usize, child_index: usize) -> Option<usize> {
        let target = self.node(parent_id).children().get(child_index)?.as_node()?;
        self.cst
            .direct_child_nodes_iter(parent_id)
            .find(|&id| std::ptr::eq(self.cst.nodes[id].node, target))
    }

    /// See [`is_known_side_effecting_target`].
    fn rejects_side_effect_free(&self, element: &'a SyntaxElement, use_id: usize, top_level: bool) -> bool {
        let bad = |r: &Resolved<'a>| match r.kind {
            SymbolKind::Event | SymbolKind::Method => true,
            SymbolKind::Property => !top_level,
            // A member of a `dynamic` value does not bind.
            _ => !top_level && matches!(r.ty, Some(TypeRef::Syntax(e, _)) if token_texts(e) == ["dynamic"]),
        };
        match element {
            SyntaxElement::Token(t) if t.kind == SyntaxKind::Identifier => {
                self.resolve_name(&t.text, t.range.start, use_id).is_some_and(|r| bad(&r))
            }
            SyntaxElement::Node(n) if n.kind() == SyntaxKind::MemberAccessExpression => {
                let c = n.children();
                if c.len() != 3 {
                    return false;
                }
                if !matches!(&c[0], SyntaxElement::Token(q) if q.is_keyword("this") || q.is_keyword("base"))
                    && self.rejects_side_effect_free(&c[0], use_id, false)
                {
                    return true;
                }
                self.resolve_expression(element, use_id).is_some_and(|r| bad(&r))
            }
            SyntaxElement::Node(n) if n.kind() == SyntaxKind::ParenthesizedExpression => {
                let c = n.children();
                c.len() == 3 && self.rejects_side_effect_free(&c[1], use_id, top_level)
            }
            _ => false,
        }
    }

    /// The target's declared type is a reference type (or a type parameter not known to be
    /// a value type): a type that is not nullable (`T`, not `T?` / `Nullable<T>`) on the
    /// left of `??` can only be one, else `X?` of a reference type the file knows.
    fn is_reference_type(&self, target: &Resolved<'a>) -> bool {
        match target.ty {
            Some(TypeRef::String | TypeRef::Array) => true,
            Some(TypeRef::Declared(id)) => matches!(
                self.cst.nodes[id].kind,
                SyntaxKind::ClassDeclaration | SyntaxKind::InterfaceDeclaration | SyntaxKind::DelegateDeclaration
            ) && !self.node(id).child_tokens().any(|t| t.text == "struct"),
            Some(TypeRef::Syntax(e, scope)) => {
                let texts = token_texts(e);
                match texts.split_last() {
                    None => false,
                    Some((&"?", inner)) => self.is_known_reference_type(inner, scope),
                    Some((&"*", _)) => false,
                    Some(_) => {
                        let (name, arity) = simple_name_and_arity(&texts);
                        !(name == Some("Nullable") && arity == 1)
                    }
                }
            }
            None => false,
        }
    }

    /// `texts` names a reference type: `object`, `string`, `dynamic`, an array, a class,
    /// interface or delegate of the file, a known class of the base class library, or a
    /// type parameter constrained to `class`.
    fn is_known_reference_type(&self, texts: &[&str], scope: usize) -> bool {
        match texts {
            [] => false,
            [k] if is_predefined_type(k) => matches!(*k, "object" | "string" | "dynamic"),
            [.., "]"] => true,
            [.., "?" | "*" | ")"] => false,
            _ => {
                let (name, arity) = simple_name_and_arity(texts);
                let Some(name) = name else { return false };
                if arity == 0 && self.is_type_parameter(name, scope) {
                    let Some(owner) = self.type_parameter_owner(name, scope) else { return false };
                    return self.node(owner).child_nodes().any(|c| {
                        c.kind() == SyntaxKind::TypeParameterConstraintClause && {
                            let t: Vec<&str> = c.tokens().map(|t| t.text.as_str()).collect();
                            t.get(1) == Some(&name) && t.iter().skip_while(|x| **x != ":").nth(1) == Some(&"class")
                        }
                    });
                }
                let decls = self.type_declarations_named(name);
                if let [id] = decls.as_slice() {
                    return matches!(
                        self.cst.nodes[*id].kind,
                        SyntaxKind::ClassDeclaration | SyntaxKind::InterfaceDeclaration | SyntaxKind::DelegateDeclaration
                    ) && !self.node(*id).child_tokens().any(|t| t.text == "struct");
                }
                decls.is_empty() && (texts.len() == 1 || texts.contains(&"<") || qualifier_is_system(texts))
                    && known_type_has_built_in_equality(name, arity)
            }
        }
    }

    /// `CanRemoveParentheses` for `(x ??= y)` replacing the coalesce expression `id`: the
    /// contexts that need no operator precedence (`??=` has none).
    fn parentheses_removable(&self, id: usize) -> bool {
        let Some(parent) = self.parent(id) else { return false };
        let info = &self.cst.nodes[id];
        let prev = info.first_tok.checked_sub(1).and_then(|i| self.significant(i)).map_or("", |t| t.text.as_str());
        let next = self.significant(info.last_tok).map_or("", |t| t.text.as_str());
        match self.cst.nodes[parent].kind {
            // `((x))`, `checked((x))`
            SyntaxKind::ParenthesizedExpression | SyntaxKind::ArrowExpressionClause | SyntaxKind::Argument => true,
            // `var y = (x)`, field / property / parameter initializers.
            SyntaxKind::LocalDeclarationStatement
            | SyntaxKind::FieldDeclaration
            | SyntaxKind::PropertyDeclaration
            | SyntaxKind::EventDeclaration
            | SyntaxKind::Parameter
            | SyntaxKind::FixedStatement => prev == "=",
            SyntaxKind::ReturnStatement | SyntaxKind::ThrowStatement => true,
            SyntaxKind::YieldStatement => prev == "return",
            // `if ((x))`, `while ((x))`, `switch ((x))`, `lock ((x))`, `using ((x))`,
            // `do { } while ((x))`, `catch when ((x))`
            SyntaxKind::IfStatement
            | SyntaxKind::WhileStatement
            | SyntaxKind::DoStatement
            | SyntaxKind::SwitchStatement
            | SyntaxKind::LockStatement
            | SyntaxKind::CatchClause => prev == "(" && next == ")",
            SyntaxKind::UsingStatement => prev == "(" && next == ")" || prev == "=",
            // `for (var y = (x); (x);)`
            SyntaxKind::ForStatement => prev == "=" || prev == ";" && next == ";",
            SyntaxKind::ForEachStatement => prev == "in",
            SyntaxKind::QueryClause | SyntaxKind::SwitchExpressionArm => true,
            // `new { a = (x) }`
            SyntaxKind::AssignmentExpression => self.parent(parent).is_some_and(|init| {
                self.cst.nodes[init].kind == SyntaxKind::InitializerExpression
                    && self.parent(init).is_some_and(|o| self.cst.nodes[o].kind == SyntaxKind::AnonymousObjectCreationExpression)
            }) && prev == "=",
            _ => false,
        }
    }

    /// `object.ReferenceEquals(...)`, `System.Object.ReferenceEquals(...)`, or
    /// `ReferenceEquals(...)` where no type of the file declares a `ReferenceEquals`.
    fn is_object_reference_equals(&self, condition: &SyntaxElement, _use_id: usize) -> bool {
        let Some(invocation) = condition.as_node() else { return false };
        let Some(callee) = invocation.children().first() else { return false };
        let texts = token_texts(callee);
        match texts.as_slice() {
            ["ReferenceEquals"] => !self.cst.nodes.iter().any(|n| {
                n.kind == SyntaxKind::MethodDeclaration && n.node.child_tokens().any(|t| t.text == "ReferenceEquals")
            }),
            ["object" | "Object", ".", "ReferenceEquals"] | ["System", ".", "Object", ".", "ReferenceEquals"] => true,
            _ => false,
        }
    }

    /// `==` between the target and `null` binds to a built-in operator (or `string`'s): the
    /// declared type is one csfmt knows has no user-defined `==`.
    fn equality_is_built_in(&self, target: &Resolved<'a>) -> bool {
        match target.ty {
            Some(TypeRef::String | TypeRef::Array) => true,
            Some(TypeRef::Declared(id)) => self.declared_type_has_built_in_equality(id, false),
            Some(TypeRef::Syntax(e, scope)) => self.type_has_built_in_equality(&token_texts(e), scope),
            None => false,
        }
    }

    fn type_has_built_in_equality(&self, texts: &[&str], scope: usize) -> bool {
        let Some((&last, inner)) = texts.split_last() else { return false };
        match last {
            "]" => return true,
            "*" | ")" => return false,
            "?" => {
                // `int?`, `decimal?`: lifted built-in `==`.
                if let [keyword] = inner
                    && is_predefined_type(keyword)
                {
                    return true;
                }
                // `(int, string)?`: `System.ValueTuple` declares no `==`.
                if inner.last() == Some(&")") {
                    return true;
                }
                if let [name] = inner {
                    let decls = self.type_declarations_named(name);
                    if let [id] = decls.as_slice()
                        && self.compares_to_null_as_nullable(*id)
                    {
                        return true;
                    }
                }
                // A nullable reference type annotation.
                return self.type_has_built_in_equality(inner, scope);
            }
            _ => {}
        }
        if let [keyword] = texts
            && is_predefined_type(keyword)
        {
            return matches!(*keyword, "object" | "string" | "dynamic");
        }
        // `Nullable<T>` is `T?`.
        if let ["Nullable", "<", inner @ .., ">"] = texts
            && self.type_declarations_named("Nullable").is_empty()
        {
            let nullable: Vec<&str> = inner.iter().copied().chain(["?"]).collect();
            return self.type_has_built_in_equality(&nullable, scope);
        }
        // `System.X`, `global::System.X`, `X`, `X<...>`.
        let (name, arity) = simple_name_and_arity(texts);
        let Some(name) = name else { return false };
        let qualified_by_system = qualifier_is_system(texts);
        if !qualified_by_system && texts.len() > 1 && !texts.contains(&"<") {
            // `A.B` other than `System.B`: unknown.
            return false;
        }
        if arity == 0 && self.is_type_parameter(name, scope) {
            return self.type_parameter_has_built_in_equality(name, scope);
        }
        let decls = self.type_declarations_named(name);
        if !decls.is_empty() {
            return decls.len() == 1 && self.declared_type_has_built_in_equality(decls[0], false);
        }
        known_type_has_built_in_equality(name, arity)
    }

    /// `S? == null` for a value type of the file: an enum, or a struct that declares no `==`
    /// (without one, C# still allows the comparison with `null`, by `HasValue`). The parts of
    /// a partial struct may be elsewhere, and a record struct has a synthesized `==`.
    fn compares_to_null_as_nullable(&self, id: usize) -> bool {
        match self.cst.nodes[id].kind {
            SyntaxKind::EnumDeclaration => true,
            SyntaxKind::StructDeclaration => !self.is_partial(id) && !self.declares_equality_operator(id),
            _ => false,
        }
    }

    fn declares_equality_operator(&self, id: usize) -> bool {
        self.node(id).child_nodes().any(|m| {
            m.kind() == SyntaxKind::OperatorDeclaration && m.child_tokens().any(|t| t.text == "==")
        })
    }

    /// A type declared in the file: interfaces and delegates compare by reference; a
    /// class does unless it, or a base class, declares `operator ==`; records synthesize it;
    /// structs and enums are not nullable without `?`.
    fn declared_type_has_built_in_equality(&self, id: usize, _nullable: bool) -> bool {
        let info = &self.cst.nodes[id];
        match info.kind {
            SyntaxKind::InterfaceDeclaration | SyntaxKind::DelegateDeclaration => true,
            SyntaxKind::ClassDeclaration => {
                if self.is_partial(id) || self.node(id).child_tokens().any(|t| t.text == "record") {
                    return false;
                }
                if self.declares_equality_operator(id) {
                    return false;
                }
                match self.node(id).child_nodes().find(|n| n.kind() == SyntaxKind::BaseList) {
                    None => true,
                    Some(base_list) => {
                        // The first base type may be a class with `==`.
                        let first: Vec<&str> = base_list
                            .children()
                            .iter()
                            .skip(1)
                            .take_while(|c| c.as_token().is_none_or(|t| t.text != ","))
                            .flat_map(token_texts)
                            .collect();
                        let (name, arity) = simple_name_and_arity(&first);
                        let Some(name) = name else { return false };
                        let decls = self.type_declarations_named(name);
                        if let [base] = decls.as_slice() {
                            return *base != id && self.declared_type_has_built_in_equality(*base, false);
                        }
                        decls.is_empty() && known_type_has_built_in_equality(name, arity)
                    }
                }
            }
            _ => false,
        }
    }

    /// `name` is a type parameter of a type or method around node `scope`.
    fn is_type_parameter(&self, name: &str, scope: usize) -> bool {
        self.type_parameter_owner(name, scope).is_some()
    }

    fn type_parameter_owner(&self, name: &str, scope: usize) -> Option<usize> {
        let mut cur = Some(scope);
        while let Some(id) = cur {
            let node = self.node(id);
            if let Some(list) = node.child_nodes().find(|n| n.kind() == SyntaxKind::TypeParameterList)
                && list.tokens().any(|t| t.kind == SyntaxKind::Identifier && t.text == name)
            {
                return Some(id);
            }
            cur = self.parent(id);
        }
        None
    }

    /// An unconstrained type parameter, or one constrained to `class` / `notnull` /
    /// `new()` / interfaces of the file: `==` with `null` is a reference comparison.
    fn type_parameter_has_built_in_equality(&self, name: &str, scope: usize) -> bool {
        let Some(owner) = self.type_parameter_owner(name, scope) else { return false };
        for clause in self.node(owner).child_nodes().filter(|n| n.kind() == SyntaxKind::TypeParameterConstraintClause) {
            let texts: Vec<&str> = clause.tokens().map(|t| t.text.as_str()).collect();
            if texts.get(1) != Some(&name) {
                continue;
            }
            // `where T : a, b, c`
            let constraints = texts.iter().skip_while(|t| **t != ":").skip(1);
            let mut parts: Vec<Vec<&str>> = vec![Vec::new()];
            for t in constraints {
                if *t == "," {
                    parts.push(Vec::new());
                } else {
                    parts.last_mut().unwrap().push(t);
                }
            }
            for part in parts {
                let ok = match part.as_slice() {
                    ["class"] | ["class", "?"] | ["notnull"] | ["new", "(", ")"] => true,
                    [n] => {
                        let decls = self.type_declarations_named(n);
                        decls.len() == 1 && self.cst.nodes[decls[0]].kind == SyntaxKind::InterfaceDeclaration
                    }
                    _ => false,
                };
                if !ok {
                    return false;
                }
            }
        }
        true
    }
}

/// A type in a declaration: a name, a predefined type, or a type node.
fn is_type_element(element: &SyntaxElement) -> bool {
    match element {
        SyntaxElement::Token(t) => t.kind == SyntaxKind::Identifier || is_predefined_type(&t.text),
        SyntaxElement::Node(n) => matches!(
            n.kind(),
            SyntaxKind::GenericName
                | SyntaxKind::QualifiedName
                | SyntaxKind::ArrayType
                | SyntaxKind::NullableType
                | SyntaxKind::TupleType
        ),
    }
}

/// The name a type declaration declares.
fn declared_type_name(node: &SyntaxNode) -> Option<&str> {
    let mut after_keyword = false;
    for child in node.children() {
        let SyntaxElement::Token(t) = child else {
            if after_keyword {
                return None;
            }
            continue;
        };
        if !after_keyword {
            if matches!(t.text.as_str(), "class" | "struct" | "record" | "interface" | "enum" | "delegate") {
                after_keyword = true;
            }
        } else if matches!(t.text.as_str(), "class" | "struct") {
            continue;
        } else if t.kind == SyntaxKind::Identifier {
            if node.kind() == SyntaxKind::DelegateDeclaration {
                // `delegate R Name(...)`: the identifier before the parameter list.
                continue;
            }
            return Some(t.text.as_str());
        } else if node.kind() != SyntaxKind::DelegateDeclaration {
            return None;
        }
    }
    if node.kind() == SyntaxKind::DelegateDeclaration {
        let ch = node.children();
        let pos = ch.iter().position(|c| {
            matches!(c, SyntaxElement::Node(n) if matches!(n.kind(), SyntaxKind::ParameterList | SyntaxKind::TypeParameterList))
        })?;
        return ch.get(pos.checked_sub(1)?)?.as_token().map(|t| t.text.as_str());
    }
    None
}

/// `List<int>` -> (`List`, 1); `System.Text.StringBuilder` -> (`StringBuilder`, 0).
fn simple_name_and_arity<'t>(texts: &[&'t str]) -> (Option<&'t str>, usize) {
    let mut depth = 0;
    let mut name = None;
    let mut arity = 0;
    for t in texts {
        match *t {
            "<" => {
                depth += 1;
                if depth == 1 {
                    arity = 1;
                }
            }
            ">" => depth -= 1,
            "," if depth == 1 => arity += 1,
            _ if depth == 0 && t.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_' || c == '@') => {
                name = Some(*t);
                arity = 0;
            }
            _ => {}
        }
    }
    (name, arity)
}

/// The type is written `System.X...` or `global::System.X...` (a namespace of the BCL).
fn qualifier_is_system(texts: &[&str]) -> bool {
    let rest = match texts {
        ["global", "::", rest @ ..] => rest,
        rest => rest,
    };
    rest.len() >= 3 && rest[0] == "System" && rest[1] == "."
}

/// Types of the base class library known to have no `operator ==` (classes, interfaces,
/// delegates), by simple name and generic arity. `Type`, `Version`, `Uri`, `Delegate`,
/// the reflection types, `XName` / `XNamespace` and `decimal` / `DateTime` declare one.
fn known_type_has_built_in_equality(name: &str, arity: usize) -> bool {
    const NON_GENERIC: &[&str] = &[
        "Object", "String", "StringBuilder", "Exception", "Stream", "MemoryStream", "FileStream",
        "BufferedStream", "StreamReader", "StreamWriter", "TextReader", "TextWriter", "StringReader",
        "StringWriter", "BinaryReader", "BinaryWriter", "FileInfo", "DirectoryInfo", "Regex", "Encoding",
        "CultureInfo", "NumberFormatInfo", "DateTimeFormatInfo", "StringComparer", "Thread", "Task",
        "CancellationTokenSource", "SemaphoreSlim", "ManualResetEvent", "AutoResetEvent",
        "ManualResetEventSlim", "ReaderWriterLockSlim", "Mutex", "Random", "WeakReference", "Stopwatch",
        "Process", "HttpClient", "XmlDocument", "XmlReader", "XmlWriter", "XDocument", "XElement",
        "ArrayList", "Hashtable", "BitArray", "NameValueCollection", "StringCollection", "Array",
        "EventArgs", "Attribute", "IEnumerable", "IEnumerator", "ICollection", "IList", "IDictionary",
        "IComparer", "IEqualityComparer", "IComparable", "IDisposable", "IAsyncDisposable",
        "IServiceProvider", "IFormatProvider", "IFormattable", "ICloneable", "IAsyncResult",
        "IConvertible", "Action", "EventHandler", "AsyncCallback", "ThreadStart",
        "ParameterizedThreadStart", "WaitCallback", "TimerCallback",
    ];
    const GENERIC: &[(&str, usize)] = &[
        ("List", 1), ("Dictionary", 2), ("HashSet", 1), ("SortedSet", 1), ("SortedDictionary", 2),
        ("SortedList", 2), ("Queue", 1), ("Stack", 1), ("LinkedList", 1), ("ConcurrentDictionary", 2),
        ("ConcurrentQueue", 1), ("ConcurrentStack", 1), ("ConcurrentBag", 1), ("BlockingCollection", 1),
        ("Collection", 1), ("ReadOnlyCollection", 1), ("ObservableCollection", 1), ("Lazy", 1),
        ("ThreadLocal", 1), ("AsyncLocal", 1), ("Task", 1), ("TaskCompletionSource", 1),
        ("WeakReference", 1), ("IEnumerable", 1), ("IEnumerator", 1), ("ICollection", 1), ("IList", 1),
        ("IDictionary", 2), ("IReadOnlyList", 1), ("IReadOnlyCollection", 1), ("IReadOnlyDictionary", 2),
        ("ISet", 1), ("IReadOnlySet", 1), ("IComparer", 1), ("IEqualityComparer", 1), ("IComparable", 1),
        ("IEquatable", 1), ("IObservable", 1), ("IObserver", 1), ("IProgress", 1), ("IQueryable", 1),
        ("IGrouping", 2), ("ILookup", 2), ("Action", 1), ("Action", 2), ("Action", 3), ("Action", 4),
        ("Func", 1), ("Func", 2), ("Func", 3), ("Func", 4), ("Func", 5), ("Predicate", 1),
        ("Comparison", 1), ("Converter", 2), ("EventHandler", 1),
    ];
    if arity == 0 {
        NON_GENERIC.contains(&name)
    } else {
        GENERIC.contains(&(name, arity))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_names() {
        assert_eq!(simple_name_and_arity(&["List", "<", "int", ">"]), (Some("List"), 1));
        assert_eq!(simple_name_and_arity(&["System", ".", "Text", ".", "StringBuilder"]), (Some("StringBuilder"), 0));
        assert_eq!(
            simple_name_and_arity(&["Dictionary", "<", "string", ",", "List", "<", "int", ">", ">"]),
            (Some("Dictionary"), 2)
        );
    }
}
