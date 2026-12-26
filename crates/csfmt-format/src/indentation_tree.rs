//! Emulation of Roslyn's indentation interval tree.
//!
//! When `dotnet format` decides whether a comment keeps its indentation, it compares the
//! comment's column with `FormattingContext.GetBaseIndentation(position)`. That lookup
//! walks an AVL interval tree built from every `IndentBlockOperation` of the document, and
//! its search (`ContextMutableIntervalTree.GetSmallestContainingIntervalWorker`) is a
//! heuristic: depending on the shape of the tree it can return an interval that is not the
//! smallest one containing the position. The result then depends on every operation in
//! the file, so this module rebuilds the same operations (from the rules
//! `IndentBlockFormattingRule`, `QueryExpressionFormattingRule` and
//! `IndentUserSettingsFormattingRule`), inserts them in the same order into the same tree,
//! and runs the same search.
//!
//! Positions are UTF-16 offsets (like Roslyn's), so span lengths compare the same way.
//!
//! Checked against the operations Roslyn's rules produce (SDK 10.0.401) on 12,335 files: the
//! spans are identical on every file without syntax errors. Two details are approximated:
//! operations with the same span are deduplicated in a stable order (Roslyn's sort is not
//! stable, which only changes which one's indentation wins), and the base token of a
//! switch expression whose governing expression is a cast starts after the cast.

use csfmt_config::{FormatOptions, LabelIndentation};
use csfmt_syntax::SyntaxKind;

use crate::cst::CstIndex;

/// How an operation's indentation is computed (`IndentBlockOption`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Base {
    /// `RelativePosition`: the enclosing indentation plus `delta` levels.
    Enclosing,
    /// `AbsolutePosition`: `delta` is the column.
    Absolute,
    /// Relative to the column of a token (or, with `first_on_line`, of the first token on
    /// that token's line) plus `delta` levels.
    Token {
        tok: usize,
        first_on_line: bool,
        /// `IndentIfConditionOfAnchorToken`.
        if_condition: bool,
        /// With `if_condition`: the first token of the `if`/`while` statement whose header
        /// holds `tok`. One more level is added when the indentation is relative to it.
        header_first: Option<usize>,
    },
    /// Relative to a token inside an interpolation hole.
    Hole,
}

/// One `IndentBlockOperation`, with its span in UTF-16 offsets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Operation {
    pub start: usize,
    pub end: usize,
    pub delta: i32,
    pub base: Base,
}

/// Builds the indent block operations Roslyn's default C# rules produce for `cst`.
pub(crate) fn operations(
    cst: &CstIndex<'_>,
    text: &str,
    options: &FormatOptions,
) -> Vec<Operation> {
    let mut ops = collect(cst, text, options, None);
    let utf16 = Utf16Map::new(text);
    for op in &mut ops {
        op.start = utf16.get(op.start);
        op.end = utf16.get(op.end);
    }
    ops
}

/// Wrapper around an interpolation hole expression, so it parses as code.
const HOLE_PREFIX: &str = "class __C\n{\n    void __M()\n    {\n        __h = ";
const HOLE_SUFFIX: &str = ";\n    }\n}\n";

/// The operations of `cst` (byte offsets into `text`). With `within`, only those of the
/// nodes inside that token range (an interpolation hole expression in its wrapper).
fn collect(
    cst: &CstIndex<'_>,
    text: &str,
    options: &FormatOptions,
    within: Option<(usize, usize)>,
) -> Vec<Operation> {
    let mut generator = Generator {
        cst,
        options,
        eof_start: cst.eof.map_or(text.len(), |t| t.range.start),
        ops: Vec::new(),
    };
    let inside = |first: usize, last_exclusive: usize| {
        within.is_none_or(|(lo, hi)| lo <= first && last_exclusive <= hi)
    };
    for (node_id, node) in cst.nodes.iter().enumerate() {
        if node.in_preprocessor_token_tree || !inside(node.first_tok, node.last_tok) {
            continue;
        }
        generator.visit(node_id);
    }
    let mut ops = generator.ops;
    // Roslyn's tree also holds the expressions of interpolation holes.
    for (idx, entry) in cst.tokens.iter().enumerate() {
        let tok = entry.token;
        if tok.kind != SyntaxKind::StringLiteral
            || !tok.text.contains('{')
            || !(tok.text.starts_with('$') || tok.text.starts_with("@$"))
            || !inside(idx, idx + 1)
            || cst.nodes[entry.parent].in_preprocessor_token_tree
        {
            continue;
        }
        for hole in csfmt_syntax::interpolation_holes(&tok.text) {
            ops.extend(hole_operations(&tok.text, tok.range.start, hole, options));
        }
    }
    ops
}

/// The operations of one interpolation hole, in the offsets of the enclosing text.
fn hole_operations(
    token_text: &str,
    token_start: usize,
    hole: csfmt_syntax::InterpolationHole,
    options: &FormatOptions,
) -> Vec<Operation> {
    let raw = &token_text[hole.start..hole.expression_end];
    let expression = raw.trim();
    if expression.is_empty() {
        return Vec::new();
    }
    let expression_start = token_start + hole.start + (raw.len() - raw.trim_start().len());
    let open_end = token_start + hole.start;
    let next_start = token_start + hole.expression_end;
    // (The line break ends a `//` comment the expression may end with.)
    let wrapper = format!("{HOLE_PREFIX}{expression}\n{HOLE_SUFFIX}");
    let parse = crate::parse_source(&wrapper, options);
    if !parse.errors().is_empty() {
        return Vec::new();
    }
    let cst = CstIndex::build(parse.syntax());
    let (lo, hi) = (HOLE_PREFIX.len(), HOLE_PREFIX.len() + expression.len());
    let first = cst.tokens.iter().position(|t| t.token.range.start >= lo);
    let last = cst.tokens.iter().rposition(|t| t.token.range.end <= hi);
    let (Some(first), Some(last)) = (first, last) else {
        return Vec::new();
    };
    let map = |p: usize| {
        if p < lo {
            open_end
        } else if p >= hi {
            next_start
        } else {
            expression_start + (p - lo)
        }
    };
    collect(&cst, &wrapper, options, Some((first, last + 1)))
        .into_iter()
        .map(|op| Operation {
            start: map(op.start),
            end: map(op.end),
            delta: op.delta,
            // Base tokens of operations inside a hole are not tokens of the document; they
            // only matter for positions inside the hole, which Roslyn never asks about.
            base: match op.base {
                Base::Token { .. } => Base::Hole,
                other => other,
            },
        })
        .collect()
}

/// Byte offset to UTF-16 offset.
struct Utf16Map {
    /// `None` for ASCII text (identity).
    table: Option<Vec<u32>>,
}

impl Utf16Map {
    fn new(text: &str) -> Self {
        if text.is_ascii() {
            return Self { table: None };
        }
        let mut table = vec![0u32; text.len() + 1];
        let mut units = 0u32;
        for (i, ch) in text.char_indices() {
            for b in 0..ch.len_utf8() {
                table[i + b] = units;
            }
            units += ch.len_utf16() as u32;
        }
        table[text.len()] = units;
        Self { table: Some(table) }
    }

    fn get(&self, byte: usize) -> usize {
        match &self.table {
            None => byte,
            Some(t) => t[byte.min(t.len() - 1)] as usize,
        }
    }
}

struct Generator<'c, 'a> {
    cst: &'c CstIndex<'a>,
    options: &'c FormatOptions,
    eof_start: usize,
    ops: Vec<Operation>,
}

impl Generator<'_, '_> {
    fn kind(&self, node_id: usize) -> SyntaxKind {
        self.cst.nodes[node_id].kind
    }

    fn tok_kind(&self, tok: usize) -> SyntaxKind {
        self.cst.tokens[tok].token.kind
    }

    fn tok_text(&self, tok: usize) -> &str {
        &self.cst.tokens[tok].token.text
    }

    fn first(&self, node_id: usize) -> usize {
        self.cst.nodes[node_id].first_tok
    }

    /// Inclusive last token.
    fn last(&self, node_id: usize) -> usize {
        self.cst.nodes[node_id].last_tok - 1
    }

    fn is_empty_node(&self, node_id: usize) -> bool {
        self.cst.nodes[node_id].last_tok <= self.cst.nodes[node_id].first_tok
    }

    fn start_of(&self, tok: usize) -> usize {
        self.cst.tokens[tok].token.range.start
    }

    fn end_of(&self, tok: usize) -> usize {
        self.cst.tokens[tok].token.range.end
    }

    /// `GetStartPositionOfSpan`: the end of the previous token.
    fn prev_end(&self, tok: usize) -> usize {
        if tok == 0 { 0 } else { self.end_of(tok - 1) }
    }

    /// `GetEndPositionOfSpan`: the start of the next token.
    fn next_start(&self, tok: usize) -> usize {
        if tok + 1 < self.cst.tokens.len() {
            self.start_of(tok + 1)
        } else {
            self.eof_start
        }
    }

    fn full_start(&self, tok: usize) -> usize {
        self.cst.tokens[tok].token.full_range().start
    }

    fn full_end(&self, tok: usize) -> usize {
        self.cst.tokens[tok].token.full_range().end
    }

    fn push(&mut self, start: usize, end: usize, delta: i32, base: Base) {
        self.ops.push(Operation {
            start,
            end,
            delta,
            base,
        });
    }

    /// `AddIndentBlockOperation(start, end)`.
    fn indent(&mut self, start_tok: usize, end_tok: usize) {
        let (s, e) = (self.prev_end(start_tok), self.next_start(end_tok));
        self.push(s, e, 1, Base::Enclosing);
    }

    /// `AddIndentBlockOperation(baseToken, start, end)` / `SetAlignmentBlockOperation`.
    fn relative(
        &mut self,
        base: usize,
        start_tok: usize,
        end_tok: usize,
        delta: i32,
        first_on_line: bool,
        if_condition: bool,
    ) {
        let (s, e) = (self.prev_end(start_tok), self.next_start(end_tok));
        let header_first = if if_condition {
            self.condition_statement_first(base)
        } else {
            None
        };
        self.push(
            s,
            e,
            delta,
            Base::Token {
                tok: base,
                first_on_line,
                if_condition,
                header_first,
            },
        );
    }

    /// `IHeaderFacts.IsOnIfStatementHeader`/`IsOnWhileStatementHeader`: the first token of
    /// the innermost `if` (else `while`) statement around `tok` whose header holds it.
    fn condition_statement_first(&self, tok: usize) -> Option<usize> {
        for kind in [SyntaxKind::IfStatement, SyntaxKind::WhileStatement] {
            let mut node = Some(self.cst.tokens[tok].parent);
            while let Some(id) = node {
                if self.kind(id) == kind {
                    let close = self
                        .cst
                        .delim_pair(id, SyntaxKind::OpenParen, SyntaxKind::CloseParen)
                        .map(|(_, close)| close);
                    if close.is_some_and(|close| tok <= close) {
                        return Some(self.first(id));
                    }
                    break;
                }
                node = self.cst.nodes[id].parent;
            }
        }
        None
    }

    /// `SetAlignmentBlockOperation(..., RelativeToFirstTokenOnBaseTokenLine)`.
    fn align(&mut self, base: usize, start_tok: usize, end_tok: usize) {
        self.relative(base, start_tok, end_tok, 0, true, false);
    }

    fn child_nodes(&self, node_id: usize) -> Vec<usize> {
        self.cst.direct_child_nodes(node_id)
    }

    fn child_token(&self, node_id: usize, kind: SyntaxKind, text: &str) -> Option<usize> {
        self.cst
            .direct_child_tokens_iter(node_id)
            .find(|&t| self.tok_kind(t) == kind && self.tok_text(t) == text)
    }

    fn child_of_kind(&self, node_id: usize, kind: SyntaxKind) -> Option<usize> {
        self.cst
            .direct_child_nodes_iter(node_id)
            .find(|&c| self.kind(c) == kind)
    }

    fn is_anonymous_method(&self, node_id: usize) -> bool {
        self.kind(node_id) == SyntaxKind::LambdaExpression
            && self
                .cst
                .direct_child_tokens_iter(node_id)
                .any(|t| self.tok_kind(t) == SyntaxKind::Keyword && self.tok_text(t) == "delegate")
    }

    fn visit(&mut self, node_id: usize) {
        if self.is_empty_node(node_id) {
            return;
        }
        self.alignment_operation(node_id);
        self.block_operation(node_id);
        self.bracket_operation(node_id);
        self.label_operation(node_id);
        self.switch_section_operation(node_id);
        self.embedded_statement_operation(node_id);
        self.constraint_clause_operation(node_id);
        self.query_operations(node_id);
        self.user_brace_operations(node_id);
        self.pattern_operations(node_id);
    }

    /// Operations of the patterns the parser keeps as flat tokens: after `is`, in switch
    /// expression arms and in `case` labels.
    fn pattern_operations(&mut self, node_id: usize) {
        let first = self.first(node_id);
        let limit = self.cst.nodes[node_id].last_tok;
        match self.kind(node_id) {
            SyntaxKind::BinaryExpression => {
                let is_tokens: Vec<usize> = self
                    .cst
                    .direct_child_tokens_iter(node_id)
                    .filter(|&t| {
                        self.tok_kind(t) == SyntaxKind::Keyword && self.tok_text(t) == "is"
                    })
                    .collect();
                for is_tok in is_tokens {
                    let parser = PatternParser { g: self, limit };
                    if let Some((pattern, _)) = parser.pattern(is_tok + 1) {
                        self.emit_pattern(&pattern, first, false);
                    }
                }
            }
            SyntaxKind::SwitchExpressionArm => {
                let end = self
                    .cst
                    .direct_child_tokens_iter(node_id)
                    .find(|&t| self.is_word(t, "when") || self.is_op(t, "=>"))
                    .unwrap_or(limit);
                let parser = PatternParser {
                    g: self,
                    limit: end,
                };
                if let Some((pattern, _)) = parser.pattern(first) {
                    self.emit_pattern(&pattern, first, true);
                }
            }
            SyntaxKind::SwitchLabel => {
                if !(self.tok_kind(first) == SyntaxKind::Keyword && self.tok_text(first) == "case")
                {
                    return;
                }
                let end = self
                    .cst
                    .direct_child_tokens_iter(node_id)
                    .find(|&t| self.is_word(t, "when"))
                    .unwrap_or(limit - 1);
                let parser = PatternParser {
                    g: self,
                    limit: end,
                };
                if let Some((pattern, _)) = parser.pattern(first + 1) {
                    self.emit_pattern(&pattern, first, false);
                }
            }
            _ => {}
        }
    }

    fn is_word(&self, tok: usize, word: &str) -> bool {
        matches!(
            self.tok_kind(tok),
            SyntaxKind::ContextualKeyword | SyntaxKind::Identifier | SyntaxKind::Keyword
        ) && self.tok_text(tok) == word
    }

    fn is_op(&self, tok: usize, op: &str) -> bool {
        self.tok_kind(tok) == SyntaxKind::Operator && self.tok_text(tok) == op
    }

    /// Emits the operations of `pattern`, whose parent node starts at `parent_first`.
    fn emit_pattern(&mut self, pattern: &Pattern, parent_first: usize, in_arm: bool) {
        match pattern {
            Pattern::Binary { first, left, right } => {
                self.emit_pattern(left, *first, in_arm);
                self.emit_pattern(right, *first, in_arm);
            }
            Pattern::Unary { first, inner }
            | Pattern::Slice {
                first,
                inner: Some(inner),
            } => {
                self.emit_pattern(inner, *first, in_arm);
            }
            Pattern::Parenthesized { open, close, inner } => {
                let (s, e) = (self.end_of(*open), self.start_of(*close));
                self.push(s, e, 1, Base::Enclosing);
                self.emit_pattern(inner, *open, in_arm);
            }
            Pattern::Recursive {
                positional,
                property,
                ..
            } => {
                if let Some((open, close, subpatterns)) = positional {
                    let (s, e) = (self.end_of(*open), self.start_of(*close));
                    self.push(s, e, 1, Base::Enclosing);
                    for sub in subpatterns {
                        self.emit_pattern(&sub.pattern, sub.first, in_arm);
                    }
                }
                if let Some((open, close, subpatterns)) = property {
                    let (open, close) = (*open, *close);
                    if parent_first != open {
                        self.relative(parent_first, open, close, 0, true, true);
                    }
                    self.align(open, open + 1, close);
                    self.indent(open + 1, close - 1);
                    for sub in subpatterns {
                        self.emit_pattern(&sub.pattern, sub.first, in_arm);
                    }
                }
            }
            Pattern::List {
                open,
                close,
                last,
                elements,
            } => {
                if !in_arm {
                    self.indent(open + 1, close - 1);
                    if *open > 0 {
                        self.align(open - 1, *open, *last);
                    }
                }
                for element in elements {
                    self.emit_pattern(element, *open, in_arm);
                }
            }
            Pattern::Slice { inner: None, .. } | Pattern::Leaf => {}
        }
    }

    /// `IndentBlockFormattingRule.AddAlignmentBlockOperation`.
    fn alignment_operation(&mut self, node_id: usize) {
        let first = self.first(node_id);
        match self.kind(node_id) {
            SyntaxKind::LambdaExpression => {
                if self.is_anonymous_method(node_id) {
                    if let Some(block) = self.child_of_kind(node_id, SyntaxKind::Block) {
                        let (s, e) = (self.first(block), self.last(block));
                        self.align(first, s, e);
                    }
                } else if let Some(arrow) = self.child_token(node_id, SyntaxKind::Operator, "=>") {
                    let last = self.last(node_id);
                    if arrow < last {
                        self.align(first, arrow + 1, last);
                    }
                }
            }
            SyntaxKind::ObjectCreationExpression
            | SyntaxKind::AnonymousObjectCreationExpression
            | SyntaxKind::ArrayCreationExpression
            | SyntaxKind::WithExpression => {
                if let Some(init) = self.child_of_kind(node_id, SyntaxKind::InitializerExpression)
                    && let Some((open, close)) = self.cst.brace_pair(init)
                {
                    self.align(first, open, close);
                }
            }
            SyntaxKind::SwitchExpression => {
                if let Some((open, close)) = self.cst.brace_pair(node_id) {
                    self.align(first, open, close);
                }
            }
            _ => {}
        }
    }

    /// `IndentBlockFormattingRule.AddBlockIndentationOperation` (`GetBracePair`).
    fn block_operation(&mut self, node_id: usize) {
        let kind = self.kind(node_id);
        let owns_braces = matches!(
            kind,
            SyntaxKind::NamespaceDeclaration
                | SyntaxKind::ClassDeclaration
                | SyntaxKind::StructDeclaration
                | SyntaxKind::UnionDeclaration
                | SyntaxKind::RecordDeclaration
                | SyntaxKind::InterfaceDeclaration
                | SyntaxKind::EnumDeclaration
                | SyntaxKind::ExtensionDeclaration
                | SyntaxKind::AccessorList
                | SyntaxKind::Block
                | SyntaxKind::SwitchStatement
                | SyntaxKind::AnonymousObjectCreationExpression
                | SyntaxKind::InitializerExpression
                | SyntaxKind::SwitchExpression
        );
        if !owns_braces {
            return;
        }
        let Some((open, close)) = self.cst.brace_pair(node_id) else {
            return;
        };
        let parent = self.cst.nodes[node_id].parent;
        let lambda_body = kind == SyntaxKind::Block
            && parent.is_some_and(|p| self.kind(p) == SyntaxKind::LambdaExpression);
        // `new T[] { }` (not `new[] { }` or `stackalloc`).
        let array_initializer = kind == SyntaxKind::InitializerExpression
            && parent.is_some_and(|p| {
                let first = self.first(p);
                self.kind(p) == SyntaxKind::ArrayCreationExpression
                    && self.tok_text(first) == "new"
                    && self.tok_kind(first + 1) != SyntaxKind::OpenBracket
            });
        if lambda_body || kind == SyntaxKind::SwitchExpression || array_initializer {
            self.align(open, open + 1, close);
        }
        if kind == SyntaxKind::Block && !self.options.indent_block_contents {
            return;
        }
        if kind == SyntaxKind::SwitchStatement && !self.options.indent_switch_labels {
            return;
        }
        self.indent(open + 1, close - 1);
    }

    /// `IndentBlockFormattingRule.AddBracketIndentationOperation` for collection expressions.
    fn bracket_operation(&mut self, node_id: usize) {
        if self.kind(node_id) != SyntaxKind::CollectionExpression {
            return;
        }
        let Some((open, close)) =
            self.cst
                .delim_pair(node_id, SyntaxKind::OpenBracket, SyntaxKind::CloseBracket)
        else {
            return;
        };
        self.indent(open + 1, close - 1);
        if open > 0 {
            self.align(open - 1, open, close);
        }
    }

    /// `IndentBlockFormattingRule.AddLabelIndentationOperation`.
    fn label_operation(&mut self, node_id: usize) {
        if self.kind(node_id) != SyntaxKind::LabeledStatement {
            return;
        }
        let ident = self.first(node_id);
        let Some(colon) = self
            .cst
            .direct_child_tokens_iter(node_id)
            .find(|&t| self.tok_kind(t) == SyntaxKind::Colon)
        else {
            return;
        };
        match self.options.indent_labels {
            LabelIndentation::OneLessThanCurrent => {
                let (s, e) = (self.start_of(ident), self.end_of(colon));
                self.push(s, e, -1, Base::Enclosing);
            }
            LabelIndentation::FlushLeft => {
                let (s, e) = (self.prev_end(ident), self.next_start(colon));
                self.push(s, e, 0, Base::Absolute);
            }
            LabelIndentation::NoChange => {}
        }
    }

    /// `IndentBlockFormattingRule.AddSwitchIndentationOperation`.
    fn switch_section_operation(&mut self, node_id: usize) {
        if self.kind(node_id) != SyntaxKind::SwitchSection {
            return;
        }
        let contents = self.options.indent_case_contents;
        let when_block = self.options.indent_case_contents_when_block;
        if !contents && !when_block {
            return;
        }
        let children = self.child_nodes(node_id);
        let labels: Vec<usize> = children
            .iter()
            .copied()
            .filter(|&c| self.kind(c) == SyntaxKind::SwitchLabel)
            .collect();
        let statements: Vec<usize> = children
            .iter()
            .copied()
            .filter(|&c| self.kind(c) != SyntaxKind::SwitchLabel && !self.is_empty_node(c))
            .collect();
        if labels.is_empty() && statements.is_empty() {
            return;
        }
        if !(contents && when_block) {
            let first_is_block = statements
                .first()
                .is_some_and(|&s| self.kind(s) == SyntaxKind::Block);
            if when_block != first_is_block {
                return;
            }
        }
        let Some(parent) = self.cst.nodes[node_id].parent else {
            return;
        };
        let last_section = self
            .child_nodes(parent)
            .into_iter()
            .rfind(|&c| self.kind(c) == SyntaxKind::SwitchSection)
            == Some(node_id);
        match (statements.first(), statements.last()) {
            (Some(&first), Some(&last)) => {
                let start_tok = self.first(first);
                let end_tok = self.last(last);
                let start = self.prev_end(start_tok);
                let end = if last_section {
                    self.next_start(end_tok)
                } else {
                    self.full_end(end_tok)
                };
                self.push(start, end, 1, Base::Enclosing);
            }
            _ => {
                if !last_section {
                    return;
                }
                let Some(&label) = labels.last() else {
                    return;
                };
                let colon = self.last(label);
                let (s, e) = (self.full_end(colon), self.next_start(colon));
                self.push(s, e, 1, Base::Enclosing);
            }
        }
    }

    /// The statement embedded in an `if`/`else`/loop/`using`/`lock`/`fixed` statement.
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
            SyntaxKind::DoStatement | SyntaxKind::ElseClause => self.first(node_id),
            _ => return None,
        };
        self.cst
            .direct_child_nodes_iter(node_id)
            .find(|&c| self.first(c) > after && !self.is_empty_node(c))
            .filter(|&c| is_statement(self.kind(c)))
    }

    /// `IndentBlockFormattingRule.AddEmbeddedStatementsIndentationOperation`.
    fn embedded_statement_operation(&mut self, node_id: usize) {
        let kind = self.kind(node_id);
        let Some(statement) = self.embedded_statement(node_id) else {
            return;
        };
        let statement_kind = self.kind(statement);
        if kind == SyntaxKind::ElseClause
            && statement_kind == SyntaxKind::IfStatement
            && self.same_line(self.first(node_id), self.first(statement))
        {
            return;
        }
        if (kind == SyntaxKind::UsingStatement && statement_kind == SyntaxKind::UsingStatement)
            || (kind == SyntaxKind::FixedStatement && statement_kind == SyntaxKind::FixedStatement)
        {
            return;
        }
        if statement_kind == SyntaxKind::Block {
            return;
        }
        let first = self.first(statement);
        let last = self.last(statement);
        if is_embedded_statement_owner(statement_kind)
            && first > 0
            && self.same_line(first - 1, first)
        {
            return;
        }
        let (s, e) = (self.full_start(first), self.full_end(last));
        self.push(s, e, 1, Base::Enclosing);
    }

    /// `FormattingHelpers.AreOnSameLine`: no line break between the two tokens.
    fn same_line(&self, a: usize, b: usize) -> bool {
        a == b || !self.cst.has_newline_within(a, b)
    }

    /// `IndentBlockFormattingRule.AddTypeParameterConstraintClauseOperation`.
    fn constraint_clause_operation(&mut self, node_id: usize) {
        if self.kind(node_id) != SyntaxKind::TypeParameterConstraintClause {
            return;
        }
        let Some(parent) = self.cst.nodes[node_id].parent else {
            return;
        };
        let base = self.first(parent);
        let (s, e) = (self.first(node_id), self.last(node_id));
        self.relative(base, s, e, 1, false, false);
    }

    /// `QueryExpressionFormattingRule.AddIndentBlockOperations`.
    fn query_operations(&mut self, node_id: usize) {
        if self.kind(node_id) != SyntaxKind::QueryExpression {
            return;
        }
        let clauses: Vec<usize> = self
            .child_nodes(node_id)
            .into_iter()
            .filter(|&c| self.kind(c) == SyntaxKind::QueryClause && !self.is_empty_node(c))
            .collect();
        let Some(&from_clause) = clauses.first() else {
            return;
        };
        let mut from_clauses = vec![from_clause];
        for &clause in &clauses[1..] {
            let keyword = self.tok_text(self.first(clause));
            if keyword == "into" {
                break;
            }
            if keyword == "from" {
                from_clauses.push(clause);
            }
        }
        for clause in from_clauses {
            let Some(in_tok) = self.child_token(clause, SyntaxKind::Keyword, "in") else {
                continue;
            };
            let last = self.last(clause);
            if in_tok < last {
                self.relative(self.first(clause), in_tok + 1, last, 1, false, false);
            }
        }
        let base = self.first(node_id);
        let end = self.last(node_id);
        if base != end {
            let start = if clauses.len() > 1 {
                self.first(clauses[1])
            } else {
                self.last(from_clause) + 1
            };
            if start <= end {
                self.relative(base, start, end, 0, false, false);
            }
        }
    }

    /// `IndentUserSettingsFormattingRule.AddIndentBlockOperations`.
    fn user_brace_operations(&mut self, node_id: usize) {
        if !self.options.indent_braces {
            return;
        }
        let kind = self.kind(node_id);
        if !matches!(
            kind,
            SyntaxKind::NamespaceDeclaration
                | SyntaxKind::ClassDeclaration
                | SyntaxKind::StructDeclaration
                | SyntaxKind::UnionDeclaration
                | SyntaxKind::RecordDeclaration
                | SyntaxKind::InterfaceDeclaration
                | SyntaxKind::EnumDeclaration
                | SyntaxKind::ExtensionDeclaration
                | SyntaxKind::AccessorList
                | SyntaxKind::Block
                | SyntaxKind::SwitchStatement
                | SyntaxKind::AnonymousObjectCreationExpression
                | SyntaxKind::InitializerExpression
                | SyntaxKind::SwitchExpression
        ) {
            return;
        }
        if kind == SyntaxKind::Block
            && self.cst.nodes[node_id].parent.is_some_and(|p| {
                self.kind(p) == SyntaxKind::LambdaExpression && !self.is_anonymous_method(p)
            })
        {
            return;
        }
        let Some((open, close)) = self.cst.brace_pair(node_id) else {
            return;
        };
        for tok in [open, close] {
            let (s, e) = (self.start_of(tok), self.end_of(tok));
            self.push(s, e, 1, Base::Enclosing);
        }
    }
}

/// A pattern, as Roslyn's parser would build it from the flat tokens.
enum Pattern {
    /// `a and b`, `a or b`.
    Binary {
        first: usize,
        left: Box<Pattern>,
        right: Box<Pattern>,
    },
    /// `not p`.
    Unary { first: usize, inner: Box<Pattern> },
    /// `(p)`.
    Parenthesized {
        open: usize,
        close: usize,
        inner: Box<Pattern>,
    },
    /// `T (a, b) { P: p } x`, with its positional and property clauses.
    Recursive {
        positional: Option<Clause>,
        property: Option<Clause>,
    },
    /// `[a, .. b] x`; `last` is its last token.
    List {
        open: usize,
        close: usize,
        last: usize,
        elements: Vec<Pattern>,
    },
    /// `..` or `.. p` in a list pattern.
    Slice {
        first: usize,
        inner: Option<Box<Pattern>>,
    },
    /// Constant, type, relational, `var` and discard patterns.
    Leaf,
}

/// A positional or property clause: its delimiters and subpatterns.
type Clause = (usize, usize, Vec<Subpattern>);

/// `name: pattern` (or an unnamed positional element); `first` is its first token.
struct Subpattern {
    first: usize,
    named: bool,
    pattern: Pattern,
}

/// Recursive-descent pattern parser over the tokens `[start, limit)`.
struct PatternParser<'p, 'c, 'a> {
    g: &'p Generator<'c, 'a>,
    limit: usize,
}

impl PatternParser<'_, '_, '_> {
    fn kind(&self, tok: usize) -> Option<SyntaxKind> {
        (tok < self.limit).then(|| self.g.tok_kind(tok))
    }

    fn is_word(&self, tok: usize, word: &str) -> bool {
        tok < self.limit && self.g.is_word(tok, word)
    }

    fn is_combinator(&self, tok: usize) -> bool {
        ["and", "or", "not", "when"]
            .iter()
            .any(|w| self.is_word(tok, w))
    }

    /// The token closing the bracket opened at `open`.
    fn matching(&self, open: usize) -> Option<usize> {
        let mut depth = 0usize;
        for tok in open..self.limit {
            match self.g.tok_kind(tok) {
                SyntaxKind::OpenParen | SyntaxKind::OpenBracket | SyntaxKind::OpenBrace => {
                    depth += 1
                }
                SyntaxKind::CloseParen | SyntaxKind::CloseBracket | SyntaxKind::CloseBrace => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return Some(tok);
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn pattern(&self, start: usize) -> Option<(Pattern, usize)> {
        let (mut left, mut next) = self.conjunction(start)?;
        while self.is_word(next, "or") {
            let (right, after) = self.conjunction(next + 1)?;
            left = Pattern::Binary {
                first: start,
                left: Box::new(left),
                right: Box::new(right),
            };
            next = after;
        }
        Some((left, next))
    }

    fn conjunction(&self, start: usize) -> Option<(Pattern, usize)> {
        let (mut left, mut next) = self.negation(start)?;
        while self.is_word(next, "and") {
            let (right, after) = self.negation(next + 1)?;
            left = Pattern::Binary {
                first: start,
                left: Box::new(left),
                right: Box::new(right),
            };
            next = after;
        }
        Some((left, next))
    }

    fn negation(&self, start: usize) -> Option<(Pattern, usize)> {
        if self.is_word(start, "not") {
            let (inner, next) = self.negation(start + 1)?;
            return Some((
                Pattern::Unary {
                    first: start,
                    inner: Box::new(inner),
                },
                next,
            ));
        }
        self.primary(start)
    }

    fn primary(&self, start: usize) -> Option<(Pattern, usize)> {
        match self.kind(start)? {
            SyntaxKind::OpenParen => {
                let close = self.matching(start)?;
                let after = close + 1;
                // `(T, U)[] x`: an array of tuples is a type pattern.
                if self.kind(after) == Some(SyntaxKind::OpenBracket) {
                    let next = self.constant_after(close);
                    return Some((Pattern::Leaf, self.designation(next)));
                }
                if !self.has_top_level_comma(start + 1, close) && self.constant(start + 1) == close
                {
                    // `(T)x` is a cast, and `(1)`, `(A.B)` or `(nameof(x))` a parenthesized
                    // expression: constant patterns. `(int)` and `(int?)` are type patterns.
                    if self.starts_operand(after) {
                        return Some((Pattern::Leaf, self.constant(after)));
                    }
                    if !is_predefined_type(self.g.tok_text(start + 1)) {
                        return Some((Pattern::Leaf, after));
                    }
                }
                let subpatterns = self.subpatterns(start + 1, close);
                if self.kind(after) == Some(SyntaxKind::OpenBrace) {
                    let (property, next) = self.property_clause(after)?;
                    return Some((
                        Pattern::Recursive {
                            positional: Some((start, close, subpatterns)),
                            property: Some(property),
                        },
                        self.designation(next),
                    ));
                }
                let next = self.designation(after);
                if next == after
                    && subpatterns.len() == 1
                    && !subpatterns[0].named
                    && !self.has_top_level_comma(start + 1, close)
                {
                    let inner = subpatterns.into_iter().next()?.pattern;
                    return Some((
                        Pattern::Parenthesized {
                            open: start,
                            close,
                            inner: Box::new(inner),
                        },
                        after,
                    ));
                }
                Some((
                    Pattern::Recursive {
                        positional: Some((start, close, subpatterns)),
                        property: None,
                    },
                    next,
                ))
            }
            SyntaxKind::OpenBracket => {
                let close = self.matching(start)?;
                let elements = self.list_elements(start + 1, close);
                let next = self.designation(close + 1);
                Some((
                    Pattern::List {
                        open: start,
                        close,
                        last: next - 1,
                        elements,
                    },
                    next,
                ))
            }
            SyntaxKind::OpenBrace => {
                let (property, next) = self.property_clause(start)?;
                Some((
                    Pattern::Recursive {
                        positional: None,
                        property: Some(property),
                    },
                    self.designation(next),
                ))
            }
            SyntaxKind::Operator
                if matches!(
                    self.g.tok_text(start),
                    "<" | "<=" | ">" | ">=" | "==" | "!="
                ) =>
            {
                Some((Pattern::Leaf, self.constant(start + 1)))
            }
            _ => {
                if self.is_word(start, "var") {
                    let next = if self.kind(start + 1) == Some(SyntaxKind::OpenParen) {
                        self.matching(start + 1)? + 1
                    } else {
                        self.designation(start + 1)
                    };
                    return Some((Pattern::Leaf, next));
                }
                let after_type = self.constant(start);
                if after_type == start {
                    return None;
                }
                let mut next = after_type;
                let mut positional = None;
                let mut property = None;
                if self.kind(next) == Some(SyntaxKind::OpenParen) {
                    let close = self.matching(next)?;
                    positional = Some((next, close, self.subpatterns(next + 1, close)));
                    next = close + 1;
                }
                if self.kind(next) == Some(SyntaxKind::OpenBrace) {
                    let (clause, after) = self.property_clause(next)?;
                    property = Some(clause);
                    next = after;
                }
                let next = self.designation(next);
                if positional.is_none() && property.is_none() {
                    return Some((Pattern::Leaf, next));
                }
                Some((
                    Pattern::Recursive {
                        positional,
                        property,
                    },
                    next,
                ))
            }
        }
    }

    /// `true` when `tok` can start the operand of a cast.
    fn starts_operand(&self, tok: usize) -> bool {
        match self.kind(tok) {
            Some(
                SyntaxKind::NumericLiteral
                | SyntaxKind::StringLiteral
                | SyntaxKind::CharLiteral
                | SyntaxKind::OpenParen,
            ) => true,
            Some(SyntaxKind::Identifier | SyntaxKind::Keyword) => {
                !self.is_combinator(tok) && !is_predefined_type(self.g.tok_text(tok))
            }
            _ => false,
        }
    }

    /// Skips the `[]` rank specifiers after the token `close`.
    fn constant_after(&self, close: usize) -> usize {
        let mut tok = close + 1;
        while self.kind(tok) == Some(SyntaxKind::OpenBracket) {
            match self.matching(tok) {
                Some(end) => tok = end + 1,
                None => break,
            }
        }
        tok
    }

    fn property_clause(&self, open: usize) -> Option<(Clause, usize)> {
        let close = self.matching(open)?;
        Some(((open, close, self.subpatterns(open + 1, close)), close + 1))
    }

    fn has_top_level_comma(&self, start: usize, end: usize) -> bool {
        self.segments(start, end).len() > 1
    }

    /// Splits `[start, end)` at its top-level commas.
    fn segments(&self, start: usize, end: usize) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut depth = 0usize;
        let mut seg = start;
        for tok in start..end {
            match self.g.tok_kind(tok) {
                SyntaxKind::OpenParen | SyntaxKind::OpenBracket | SyntaxKind::OpenBrace => {
                    depth += 1
                }
                SyntaxKind::CloseParen | SyntaxKind::CloseBracket | SyntaxKind::CloseBrace => {
                    depth = depth.saturating_sub(1);
                }
                SyntaxKind::Comma if depth == 0 => {
                    out.push((seg, tok));
                    seg = tok + 1;
                }
                _ => {}
            }
        }
        if seg < end {
            out.push((seg, end));
        }
        out
    }

    fn subpatterns(&self, start: usize, end: usize) -> Vec<Subpattern> {
        let mut out = Vec::new();
        for (s, e) in self.segments(start, end) {
            // `Name:` or `A.B.C:` (an extended property pattern).
            let mut tok = s;
            let mut pattern_start = s;
            while tok < e && self.g.tok_kind(tok) == SyntaxKind::Identifier {
                if tok + 1 < e && self.g.tok_kind(tok + 1) == SyntaxKind::Colon {
                    pattern_start = tok + 2;
                    break;
                }
                if tok + 1 < e && self.g.tok_kind(tok + 1) == SyntaxKind::Dot {
                    tok += 2;
                } else {
                    break;
                }
            }
            let parser = PatternParser {
                g: self.g,
                limit: e,
            };
            if let Some((pattern, _)) = parser.pattern(pattern_start) {
                out.push(Subpattern {
                    first: s,
                    named: pattern_start != s,
                    pattern,
                });
            }
        }
        out
    }

    fn list_elements(&self, start: usize, end: usize) -> Vec<Pattern> {
        let mut out = Vec::new();
        for (s, e) in self.segments(start, end) {
            let parser = PatternParser {
                g: self.g,
                limit: e,
            };
            if self.g.is_op(s, "..") {
                let inner = parser.pattern(s + 1).map(|(p, _)| Box::new(p));
                out.push(Pattern::Slice { first: s, inner });
            } else if let Some((pattern, _)) = parser.pattern(s) {
                out.push(pattern);
            }
        }
        out
    }

    /// Skips a designation (`x`, `_`) at `tok`.
    fn designation(&self, tok: usize) -> usize {
        match self.kind(tok) {
            Some(SyntaxKind::Identifier) if !self.is_combinator(tok) => tok + 1,
            Some(SyntaxKind::ContextualKeyword) if !self.is_combinator(tok) => tok + 1,
            _ => tok,
        }
    }

    /// Skips a type or constant expression starting at `start`.
    fn constant(&self, start: usize) -> usize {
        let mut tok = start;
        let mut operand = false;
        while let Some(kind) = self.kind(tok) {
            match kind {
                SyntaxKind::Identifier
                | SyntaxKind::ContextualKeyword
                | SyntaxKind::Keyword
                | SyntaxKind::NumericLiteral
                | SyntaxKind::StringLiteral
                | SyntaxKind::CharLiteral
                    if !operand =>
                {
                    if self.is_combinator(tok) || self.g.tok_text(tok) == "is" {
                        break;
                    }
                    let text = self.g.tok_text(tok);
                    let function_like = matches!(
                        text,
                        "nameof" | "typeof" | "sizeof" | "default" | "checked" | "unchecked"
                    );
                    tok += 1;
                    if function_like && self.kind(tok) == Some(SyntaxKind::OpenParen) {
                        match self.matching(tok) {
                            Some(close) => tok = close + 1,
                            None => break,
                        }
                    }
                    operand = true;
                }
                SyntaxKind::Dot if operand => {
                    tok += 1;
                    operand = false;
                }
                SyntaxKind::Operator if operand && self.g.tok_text(tok) == "::" => {
                    tok += 1;
                    operand = false;
                }
                SyntaxKind::Operator if operand && self.g.tok_text(tok) == "<" => {
                    match self.generic_close(tok) {
                        Some(close) => tok = close + 1,
                        None => break,
                    }
                }
                SyntaxKind::OpenBracket if operand => {
                    // `T[]`, `T[,]`.
                    let mut end = tok + 1;
                    while self.kind(end) == Some(SyntaxKind::Comma) {
                        end += 1;
                    }
                    if self.kind(end) == Some(SyntaxKind::CloseBracket) {
                        tok = end + 1;
                    } else {
                        break;
                    }
                }
                SyntaxKind::Operator
                    if matches!(self.g.tok_text(tok), "-" | "+" | "!" | "~") && !operand =>
                {
                    tok += 1;
                }
                SyntaxKind::Operator
                    if operand
                        && matches!(self.g.tok_text(tok), "+" | "-" | "*" | "/" | "%" | "<<") =>
                {
                    tok += 1;
                    operand = false;
                }
                _ => break,
            }
        }
        tok
    }

    /// The `>` closing a type argument list opened at `open`.
    fn generic_close(&self, open: usize) -> Option<usize> {
        let mut depth = 0usize;
        for tok in open..self.limit {
            match self.g.tok_kind(tok) {
                SyntaxKind::Operator => match self.g.tok_text(tok) {
                    "<" => depth += 1,
                    ">" => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(tok);
                        }
                    }
                    ">>" if depth >= 2 => {
                        depth -= 2;
                        if depth == 0 {
                            return Some(tok);
                        }
                    }
                    "?" | "*" | "::" => {}
                    _ => return None,
                },
                SyntaxKind::Identifier
                | SyntaxKind::Keyword
                | SyntaxKind::ContextualKeyword
                | SyntaxKind::Comma
                | SyntaxKind::Dot
                | SyntaxKind::OpenBracket
                | SyntaxKind::CloseBracket
                | SyntaxKind::OpenParen
                | SyntaxKind::CloseParen => {}
                _ => return None,
            }
        }
        None
    }
}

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
            | "void"
    )
}

fn is_statement(kind: SyntaxKind) -> bool {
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

fn is_embedded_statement_owner(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::DoStatement
            | SyntaxKind::FixedStatement
            | SyntaxKind::ForEachStatement
            | SyntaxKind::ForStatement
            | SyntaxKind::IfStatement
            | SyntaxKind::LabeledStatement
            | SyntaxKind::LockStatement
            | SyntaxKind::UsingStatement
            | SyntaxKind::WhileStatement
    )
}

/// Debug view: the span of the interval Roslyn's `GetBaseIndentation` would use at each
/// UTF-16 `position`.
#[doc(hidden)]
pub fn debug_containing_spans(
    source: &str,
    options: &FormatOptions,
    positions: &[usize],
) -> Vec<Option<(usize, usize)>> {
    let parse = crate::parse_source(source, options);
    let cst = CstIndex::build(parse.syntax());
    let length = source.encode_utf16().count();
    let tree = IndentationTree::build(
        operations(&cst, source, options),
        length,
        options.indent_size,
    );
    positions.iter().map(|&p| tree.containing_span(p)).collect()
}

/// Debug view for parity checks against Roslyn: every operation as
/// `start end delta option base`, like the reference dump.
#[doc(hidden)]
pub fn debug_operations(source: &str, options: &FormatOptions) -> Vec<String> {
    let parse = crate::parse_source(source, options);
    let cst = CstIndex::build(parse.syntax());
    let utf16 = Utf16Map::new(source);
    operations(&cst, source, options)
        .into_iter()
        .map(|op| {
            let (option, base) = match op.base {
                Base::Enclosing => (4, -1),
                Base::Hole => (2, -2),
                Base::Absolute => (8, -1),
                Base::Token {
                    tok,
                    first_on_line,
                    if_condition,
                    ..
                } => (
                    if first_on_line { 2 } else { 4 } | if if_condition { 0x10 } else { 0 },
                    utf16.get(cst.tokens[tok].token.range.start) as i64,
                ),
            };
            format!("{} {} {} {} {}", op.start, op.end, op.delta, option, base)
        })
        .collect()
}

/// What a node of the interval tree holds (`IndentationData`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Data {
    /// `SimpleIndentationData`: a fixed column.
    Simple(i64),
    /// `RelativeIndentationData` of an operation (by index), computed when asked.
    Relative(usize),
    /// `AdjustedIndentationData`: a relative indentation plus a fixed adjustment.
    Adjusted(usize, i64),
}

struct TreeNode {
    start: usize,
    end: usize,
    data: Data,
    left: Option<usize>,
    right: Option<usize>,
    height: i32,
    max_end_node: usize,
}

/// Roslyn's `FormattingContext` indentation tree, built from the operations of a document.
pub(crate) struct IndentationTree {
    nodes: Vec<TreeNode>,
    root: Option<usize>,
    ops: Vec<Operation>,
    indent_size: i64,
}

/// How the formatted document places tokens, to evaluate relative indentations.
pub(crate) trait TokenColumns {
    /// The formatted column of token `tok`.
    fn column(&self, tok: usize) -> usize;
    /// The first token on the formatted line of token `tok`.
    fn first_on_line(&self, tok: usize) -> usize;
}

impl IndentationTree {
    /// `FormattingContext.Initialize` and `AddIndentBlockOperations` for a whole document
    /// whose length is `length` (UTF-16 units).
    pub(crate) fn build(mut ops: Vec<Operation>, length: usize, indent_size: usize) -> Self {
        let mut tree = Self {
            nodes: Vec::with_capacity(ops.len() + 1),
            root: None,
            ops: Vec::new(),
            indent_size: indent_size as i64,
        };
        // The root interval: the whole document, at column 0.
        tree.insert(0, length, Data::Simple(0));
        let mut seen = std::collections::HashSet::with_capacity(ops.len() + 1);
        seen.insert((0, length));
        // Operations that would contain the root span are dropped.
        ops.retain(|op| !(op.start == 0 && op.end >= length));
        // `IndentBlockOperationComparer` (Roslyn's sort is not stable; this one is).
        let is_relative = |op: &Operation| matches!(op.base, Base::Token { .. } | Base::Hole);
        ops.sort_by(|a, b| {
            a.start.cmp(&b.start).then(b.end.cmp(&a.end)).then_with(|| {
                if is_relative(a) && is_relative(b) {
                    b.delta.cmp(&a.delta)
                } else {
                    std::cmp::Ordering::Equal
                }
            })
        });
        for op in ops {
            if op.start == op.end || !seen.insert((op.start, op.end)) {
                continue;
            }
            let data = match op.base {
                Base::Token { .. } | Base::Hole => {
                    tree.ops.push(op);
                    Data::Relative(tree.ops.len() - 1)
                }
                Base::Absolute => Data::Simple(i64::from(op.delta)),
                Base::Enclosing => {
                    let adjustment = i64::from(op.delta) * tree.indent_size;
                    match tree
                        .smallest_containing(op.start)
                        .map(|n| tree.nodes[n].data)
                    {
                        None => Data::Simple(adjustment),
                        Some(Data::Simple(column)) => Data::Simple(column + adjustment),
                        Some(Data::Relative(rel)) if adjustment == 0 => Data::Relative(rel),
                        Some(Data::Relative(rel)) => Data::Adjusted(rel, adjustment),
                        Some(Data::Adjusted(rel, adj)) if adj + adjustment == 0 => {
                            Data::Relative(rel)
                        }
                        Some(Data::Adjusted(rel, adj)) => Data::Adjusted(rel, adj + adjustment),
                    }
                }
            };
            tree.insert(op.start, op.end, data);
        }
        tree
    }

    /// `FormattingContext.GetBaseIndentation(position)`.
    pub(crate) fn base_indentation(
        &self,
        position: usize,
        columns: &dyn TokenColumns,
    ) -> Option<i64> {
        let node = self.smallest_containing(position)?;
        self.indentation(self.nodes[node].data, columns)
    }

    /// The span of the interval `GetBaseIndentation(position)` uses.
    pub(crate) fn containing_span(&self, position: usize) -> Option<(usize, usize)> {
        self.smallest_containing(position)
            .map(|n| (self.nodes[n].start, self.nodes[n].end))
    }

    fn indentation(&self, data: Data, columns: &dyn TokenColumns) -> Option<i64> {
        match data {
            Data::Simple(column) => Some(column),
            Data::Relative(op) => self.relative_indentation(&self.ops[op], columns),
            Data::Adjusted(op, adjustment) => {
                Some(self.relative_indentation(&self.ops[op], columns)? + adjustment)
            }
        }
    }

    /// `RelativeIndentationData.Indentation`.
    fn relative_indentation(&self, op: &Operation, columns: &dyn TokenColumns) -> Option<i64> {
        let Base::Token {
            tok,
            first_on_line,
            header_first,
            ..
        } = op.base
        else {
            return None;
        };
        let anchor = if first_on_line {
            columns.first_on_line(tok)
        } else {
            tok
        };
        let mut delta = i64::from(op.delta);
        if header_first == Some(anchor) {
            delta += 1;
        }
        Some(columns.column(anchor) as i64 + delta * self.indent_size)
    }

    fn max_end(&self, node: Option<usize>) -> usize {
        node.map_or(0, |n| self.nodes[self.nodes[n].max_end_node].end)
    }

    fn height(&self, node: Option<usize>) -> i32 {
        node.map_or(0, |n| self.nodes[n].height)
    }

    fn balance_factor(&self, node: Option<usize>) -> i32 {
        node.map_or(0, |n| {
            self.height(self.nodes[n].left) - self.height(self.nodes[n].right)
        })
    }

    fn insert(&mut self, start: usize, end: usize, data: Data) {
        let id = self.nodes.len();
        self.nodes.push(TreeNode {
            start,
            end,
            data,
            left: None,
            right: None,
            height: 1,
            max_end_node: id,
        });
        self.root = Some(self.insert_at(self.root, id, start));
    }

    /// `MutableIntervalTree<T>.Insert`.
    fn insert_at(&mut self, root: Option<usize>, new: usize, new_start: usize) -> usize {
        let Some(root) = root else {
            return new;
        };
        let (left, right) = if new_start < self.nodes[root].start {
            (
                Some(self.insert_at(self.nodes[root].left, new, new_start)),
                self.nodes[root].right,
            )
        } else {
            (
                self.nodes[root].left,
                Some(self.insert_at(self.nodes[root].right, new, new_start)),
            )
        };
        self.set_left_right(root, left, right);
        match self.balance_factor(Some(root)) {
            -2 => {
                if self.balance_factor(self.nodes[root].right) == -1 {
                    self.left_rotation(root)
                } else {
                    self.inner_right_outer_left_rotation(root)
                }
            }
            2 => {
                if self.balance_factor(self.nodes[root].left) == 1 {
                    self.right_rotation(root)
                } else {
                    self.inner_left_outer_right_rotation(root)
                }
            }
            _ => root,
        }
    }

    /// `Node.SetLeftRight`.
    fn set_left_right(&mut self, node: usize, left: Option<usize>, right: Option<usize>) {
        let height = 1 + self.height(left).max(self.height(right));
        let this_end = self.nodes[node].end;
        let left_end = self.max_end(left);
        let right_end = self.max_end(right);
        let max_end_node = if this_end >= left_end && this_end >= right_end {
            node
        } else if left_end >= right_end
            && let Some(l) = left
        {
            self.nodes[l].max_end_node
        } else if let Some(r) = right {
            self.nodes[r].max_end_node
        } else {
            node
        };
        let n = &mut self.nodes[node];
        n.left = left;
        n.right = right;
        n.height = height;
        n.max_end_node = max_end_node;
    }

    fn right_rotation(&mut self, node: usize) -> usize {
        let old_left = self.nodes[node].left.expect("left child");
        let (ol_left, ol_right) = (self.nodes[old_left].left, self.nodes[old_left].right);
        self.set_left_right(node, ol_right, self.nodes[node].right);
        self.set_left_right(old_left, ol_left, Some(node));
        old_left
    }

    fn left_rotation(&mut self, node: usize) -> usize {
        let old_right = self.nodes[node].right.expect("right child");
        let (or_left, or_right) = (self.nodes[old_right].left, self.nodes[old_right].right);
        self.set_left_right(node, self.nodes[node].left, or_left);
        self.set_left_right(old_right, Some(node), or_right);
        old_right
    }

    fn inner_right_outer_left_rotation(&mut self, node: usize) -> usize {
        let old_right = self.nodes[node].right.expect("right child");
        let new_top = self.nodes[old_right].left.expect("right-left grandchild");
        let (nt_left, nt_right) = (self.nodes[new_top].left, self.nodes[new_top].right);
        self.set_left_right(node, self.nodes[node].left, nt_left);
        self.set_left_right(old_right, nt_right, self.nodes[old_right].right);
        self.set_left_right(new_top, Some(node), Some(old_right));
        new_top
    }

    fn inner_left_outer_right_rotation(&mut self, node: usize) -> usize {
        let old_left = self.nodes[node].left.expect("left child");
        let new_top = self.nodes[old_left].right.expect("left-right grandchild");
        let (nt_left, nt_right) = (self.nodes[new_top].left, self.nodes[new_top].right);
        self.set_left_right(node, nt_right, self.nodes[node].right);
        self.set_left_right(old_left, self.nodes[old_left].left, nt_left);
        self.set_left_right(new_top, Some(old_left), Some(node));
        new_top
    }

    /// `ContextMutableIntervalTree.GetSmallestContainingIntervalWorker(position, 0)`,
    /// heuristic search included: it can miss the smallest interval.
    fn smallest_containing(&self, start: usize) -> Option<usize> {
        let root = self.root?;
        if self.max_end(Some(root)) < start {
            return None;
        }
        let end = start;
        let contains = |n: usize| self.nodes[n].start <= start && start < self.nodes[n].end;
        let len = |n: usize| self.nodes[n].end - self.nodes[n].start;
        let mut result: Option<usize> = None;
        let mut spine = vec![root];
        'outer: while let Some(&current) = spine.last() {
            if self.nodes[current].start <= start
                && let Some(right) = self.nodes[current].right
                && end < self.max_end(Some(right))
            {
                spine.push(right);
                continue;
            }
            if let Some(left) = self.nodes[current].left
                && end <= self.max_end(Some(left))
            {
                spine.push(left);
                continue;
            }
            while let Some(current) = spine.pop() {
                if contains(current) {
                    match result {
                        None => result = Some(current),
                        Some(r) => {
                            if self.nodes[r].start <= self.nodes[current].start
                                && len(current) < len(r)
                            {
                                result = Some(current);
                            }
                        }
                    }
                }
                let Some(&parent) = spine.last() else {
                    return result;
                };
                if self.nodes[parent].left == Some(current) {
                    continue;
                }
                if self.nodes[parent].right == Some(current)
                    && let Some(left) = self.nodes[parent].left
                    && end <= self.max_end(Some(left))
                    && (result.is_none() || self.nodes[parent].start == self.nodes[current].start)
                {
                    spine.push(left);
                    continue 'outer;
                }
            }
        }
        result
    }
}

/// Roslyn's view of the comments of the document before formatting: its indentation tree
/// and, for every token, the comment lines of the trivia before it. Built on first use.
pub(crate) struct OriginalLayout<'s> {
    source: &'s str,
    options: &'s FormatOptions,
    /// The parse of `source` the caller already has.
    parse: &'s csfmt_syntax::Parse,
    /// The token index of `parse`, shared by the tables below and by the passes that run on
    /// the unchanged document ([`OriginalLayout::cst`]).
    cst: std::cell::OnceCell<CstIndex<'s>>,
    built: std::cell::OnceCell<Option<Layout>>,
    /// Per token of the document before the whitespace passes: whether a line of the trivia
    /// before it ends with whitespace (see `gap_has_whitespace_before_line_break`).
    whitespace_before_line_breaks: std::cell::OnceCell<Vec<bool>>,
    /// Per token: whether it starts a line (after a line break in the trivia before it).
    line_starts: std::cell::OnceCell<Vec<bool>>,
    /// Per token: its visual column (tabs to `tab_width` stops).
    columns: std::cell::OnceCell<Vec<usize>>,
}

struct Layout {
    tree: IndentationTree,
    token_count: usize,
    /// UTF-16 start position of every token.
    token_starts: Vec<usize>,
    /// Per token: the comments starting a line in the trivia before it, as
    /// `(UTF-16 position, column)`, when that trivia is otherwise left alone by Roslyn
    /// (`CodeShapeAnalyzer`); `None` when Roslyn reformats it anyway or it has no comment.
    gaps: Vec<Option<Vec<(usize, usize)>>>,
    /// Per token: its UTF-16 start position.
    positions: Vec<usize>,
}

impl<'s> OriginalLayout<'s> {
    /// `source` is the document before the whitespace passes (same tokens) and `parse` its
    /// parse with `options`.
    pub(crate) fn new(
        source: &'s str,
        options: &'s FormatOptions,
        parse: &'s csfmt_syntax::Parse,
    ) -> Self {
        Self {
            source,
            options,
            parse,
            cst: std::cell::OnceCell::new(),
            built: std::cell::OnceCell::new(),
            whitespace_before_line_breaks: std::cell::OnceCell::new(),
            line_starts: std::cell::OnceCell::new(),
            columns: std::cell::OnceCell::new(),
        }
    }

    /// The visual column of token `tok` before formatting. `None` when `token_count` does
    /// not match the document's tokens.
    pub(crate) fn column(&self, tok: usize, token_count: usize) -> Option<usize> {
        let columns = self.columns.get_or_init(|| {
            let cst = self.cst();
            let tab = self.options.tab_width.max(1);
            cst.tokens
                .iter()
                .map(|e| {
                    let start = e.token.range.start;
                    let line_start = self.source[..start].rfind('\n').map_or(0, |i| i + 1);
                    self.source[line_start..start].chars().fold(0, |col, c| {
                        if c == '\t' { col + tab - col % tab } else { col + 1 }
                    })
                })
                .collect()
        });
        (columns.len() == token_count).then(|| columns[tok])
    }

    /// The first token of the line holding token `tok` before formatting
    /// (`TokenStream.FirstTokenOfBaseTokenLine` on the original text).
    pub(crate) fn first_token_of_line(&self, tok: usize, token_count: usize) -> Option<usize> {
        let mut first = tok;
        while first > 0 && !self.starts_line(first, token_count)? {
            first -= 1;
        }
        Some(first)
    }

    /// Whether a line of the trivia before token `tok` (the previous token's trailing trivia
    /// and `tok`'s leading trivia), before the whitespace passes removed it, ends with
    /// whitespace: trailing whitespace or a line holding only whitespace, which always makes
    /// `CodeShapeAnalyzer` format that trivia. `None` when `token_count` does not match.
    pub(crate) fn gap_has_whitespace_before_line_break(
        &self,
        tok: usize,
        token_count: usize,
    ) -> Option<bool> {
        let flags = self.whitespace_before_line_breaks.get_or_init(|| {
            let cst = self.cst();
            (0..cst.tokens.len())
                .map(|i| {
                    let previous = i.checked_sub(1).map(|p| cst.tokens[p].token);
                    let trivia: Vec<_> = previous
                        .into_iter()
                        .flat_map(|p| p.trailing_trivia.iter())
                        .chain(cst.tokens[i].token.leading_trivia.iter())
                        .collect();
                    trivia.windows(2).any(|w| {
                        w[0].kind == SyntaxKind::Whitespace && w[1].kind == SyntaxKind::EndOfLine
                    })
                })
                .collect()
        });
        (flags.len() == token_count).then(|| flags[tok])
    }

    /// Whether token `tok` started a line before formatting. `None` when `token_count` does
    /// not match the document's tokens.
    pub(crate) fn starts_line(&self, tok: usize, token_count: usize) -> Option<bool> {
        let starts = self.line_starts.get_or_init(|| {
            let cst = self.cst();
            let mut prev_end = 0;
            cst.tokens
                .iter()
                .map(|e| {
                    let range = e.token.range;
                    let starts = range.start == 0
                        || self.source[prev_end.min(range.start)..range.start].contains('\n');
                    prev_end = range.end;
                    starts
                })
                .collect()
        });
        (starts.len() == token_count).then(|| starts[tok])
    }

    /// The document before the whitespace passes.
    pub(crate) fn source(&self) -> &'s str {
        self.source
    }

    /// Its parse.
    pub(crate) fn parse(&self) -> &'s csfmt_syntax::Parse {
        self.parse
    }

    /// The token index of the document before the whitespace passes. Built on first use.
    pub(crate) fn cst(&self) -> &CstIndex<'s> {
        self.cst.get_or_init(|| CstIndex::build(self.parse.syntax()))
    }

    fn layout(&self) -> Option<&Layout> {
        self.built
            .get_or_init(|| {
                if !self.parse.errors().is_empty() {
                    return None;
                }
                let cst = self.cst();
                let utf16 = Utf16Map::new(self.source);
                let length = utf16.get(self.source.len());
                let tree = IndentationTree::build(
                    operations(cst, self.source, self.options),
                    length,
                    self.options.indent_size,
                );
                let gaps = (0..cst.tokens.len())
                    .map(|i| untouched_comment_lines(cst, i, &utf16))
                    .collect();
                let positions =
                    cst.tokens.iter().map(|e| utf16.get(e.token.range.start)).collect();
                Some(Layout {
                    tree,
                    token_count: cst.tokens.len(),
                    token_starts: cst.tokens.iter().map(|e| utf16.get(e.token.range.start)).collect(),
                    gaps,
                    positions,
                })
            })
            .as_ref()
    }

    /// `FormattingContext.GetBaseIndentation` at the start of token `tok`: the indentation
    /// Roslyn gives a token that starts a line under a line operation. `None` when the tree
    /// cannot be built (syntax errors) or `token_count` does not match.
    pub(crate) fn base_indentation_at(
        &self,
        tok: usize,
        token_count: usize,
        columns: &dyn TokenColumns,
    ) -> Option<usize> {
        let layout = self.layout()?;
        if layout.token_count != token_count {
            return None;
        }
        let position = *layout.positions.get(tok)?;
        usize::try_from(layout.tree.base_indentation(position, columns)?).ok()
    }

    /// `Some(true)` when the trivia before token `tok` is one `keeps_comments` analyzes and
    /// a comment of it is away from its base indentation, so Roslyn reformats the trivia;
    /// `None` when that is not known.
    pub(crate) fn comment_off_base_indentation(
        &self,
        tok: usize,
        token_count: usize,
        columns: &dyn TokenColumns,
    ) -> Option<bool> {
        if self.options.indent_style == csfmt_config::IndentStyle::Tab {
            return None;
        }
        let layout = self.layout()?;
        if layout.token_count != token_count {
            return None;
        }
        let comments = layout.gaps.get(tok)?.as_ref()?;
        Some(comments.iter().any(|&(position, column)| {
            layout.tree.base_indentation(position, columns) != Some(column as i64)
        }))
    }

    /// `GetBaseIndentation` for a position in the trivia before token `tok` (with the
    /// caller's formatted token columns), when known.
    pub(crate) fn base_indentation_before(
        &self,
        tok: usize,
        token_count: usize,
        columns: &dyn TokenColumns,
    ) -> Option<usize> {
        let layout = self.layout()?;
        if layout.token_count != token_count {
            return None;
        }
        let position = layout.token_starts.get(tok)?.checked_sub(1)?;
        layout.tree.base_indentation(position, columns).map(|c| c.max(0) as usize)
    }

    /// `GetBaseIndentation` at byte `offset` of the document before the whitespace passes
    /// (with the caller's formatted token columns), when known.
    pub(crate) fn base_indentation_at_offset(
        &self,
        offset: usize,
        token_count: usize,
        columns: &dyn TokenColumns,
    ) -> Option<usize> {
        let layout = self.layout()?;
        if layout.token_count != token_count {
            return None;
        }
        let position = self.source.get(..offset)?.encode_utf16().count();
        layout.tree.base_indentation(position, columns).map(|c| c.max(0) as usize)
    }

    /// `true` when Roslyn leaves the comment lines before token `tok` exactly where they
    /// are: the trivia needs no other change and every comment sits at the column
    /// `GetBaseIndentation` gives for its position. `token_count` is the number of tokens of
    /// the caller's tree (which must match), `columns` its formatted token columns.
    pub(crate) fn keeps_comments(
        &self,
        tok: usize,
        token_count: usize,
        columns: &dyn TokenColumns,
    ) -> bool {
        if self.options.indent_style == csfmt_config::IndentStyle::Tab {
            // With tabs, Roslyn always reformats such trivia.
            return false;
        }
        let Some(layout) = self.layout() else {
            return false;
        };
        if layout.token_count != token_count {
            return false;
        }
        let Some(Some(comments)) = layout.gaps.get(tok) else {
            return false;
        };
        comments.iter().all(|&(position, column)| {
            layout.tree.base_indentation(position, columns) == Some(column as i64)
        })
    }
}

/// The comment lines of the trivia before token `tok` (the previous token's trailing trivia
/// and `tok`'s leading trivia) as `(UTF-16 position, column)`, if Roslyn's
/// `CodeShapeAnalyzer` would only look at their columns to decide whether to reformat it:
/// no tab or trailing whitespace, no whitespace-only line, no documentation comment, no
/// directive but at column 0 (`#region`/`#endregion` count as comments), and every comment
/// first on its line.
fn untouched_comment_lines(
    cst: &CstIndex<'_>,
    tok: usize,
    utf16: &Utf16Map,
) -> Option<Vec<(usize, usize)>> {
    let token = cst.tokens[tok].token;
    let previous = tok.checked_sub(1).map(|p| cst.tokens[p].token);
    let trivia = previous
        .into_iter()
        .flat_map(|p| p.trailing_trivia.iter())
        .chain(token.leading_trivia.iter());
    let mut comments = Vec::new();
    let mut after_line_break = previous.is_none();
    let mut indentation = 0usize;
    let mut noisy = false;
    let mut trailing_space = false;
    for t in trivia {
        match t.kind {
            SyntaxKind::Whitespace => {
                if !after_line_break || noisy {
                    trailing_space = true;
                } else if t.text.contains('\t') {
                    return None;
                } else {
                    indentation += t.text.chars().count();
                }
            }
            SyntaxKind::EndOfLine => {
                if trailing_space || (indentation > 0 && !noisy) {
                    return None;
                }
                after_line_break = true;
                indentation = 0;
                noisy = false;
                trailing_space = false;
            }
            SyntaxKind::SingleLineComment | SyntaxKind::MultiLineComment => {
                if after_line_break {
                    if noisy {
                        return None;
                    }
                    comments.push((utf16.get(t.range.start), indentation));
                }
                noisy = true;
                trailing_space = false;
            }
            // `#region` and `#endregion` are checked like comments (`OnRegion`).
            SyntaxKind::PreprocessorDirective
                if after_line_break
                    && !noisy
                    && matches!(
                        t.text.trim_start_matches('#').split_whitespace().next(),
                        Some("region" | "endregion")
                    ) =>
            {
                comments.push((utf16.get(t.range.start), indentation));
                noisy = true;
                trailing_space = false;
            }
            // A directive at column 0 on its own line is left alone too.
            SyntaxKind::PreprocessorDirective
                if after_line_break
                    && indentation == 0
                    && !noisy
                    && !matches!(
                        t.text.trim_start_matches('#').split_whitespace().next(),
                        Some("region" | "endregion")
                    ) =>
            {
                indentation = 0;
                noisy = false;
                trailing_space = false;
            }
            _ => return None,
        }
    }
    (!comments.is_empty()).then_some(comments)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Operations as `start end delta option base`, without empty or repeated spans.
    fn dump(source: &str) -> Vec<String> {
        let options = FormatOptions::default();
        let mut lines: Vec<(usize, usize, String)> = debug_operations(source, &options)
            .into_iter()
            .map(|l| {
                let mut f = l.split(' ');
                let start = f.next().unwrap().parse().unwrap();
                let end = f.next().unwrap().parse().unwrap();
                (start, end, l)
            })
            .filter(|(s, e, _)| s != e)
            .collect();
        lines.sort();
        lines.dedup();
        lines.into_iter().map(|(_, _, l)| l).collect()
    }

    #[test]
    fn operations_match_roslyns() {
        // Dumped from Roslyn's own rules (SDK 10.0.401) for this document; the base of the
        // operation inside the interpolation hole is not a document token (`-2`).
        let source = "namespace N\n{\n    class C<T> where T : class\n    {\n        int P { get; set; }\n        void M(object o, int[] xs)\n        {\n            var f = x => x + 1;\n            var g = delegate (int a) { return a; };\n            var h = new { A = 1 };\n            var i = new int[] { 1 };\n            var j = new C<T> { P = 1 };\n            int[] k = [1, 2];\n            var s = o switch { (1, 2) => 1, [1, ..] => 2, { P: > 1 } => 3, _ => 4 };\n            if (o is C<T> { P: 1 } c && o is not (int or long)) { }\n            switch (o) { case 1: break; case string { Length: 2 }: F(); break; default: break; }\n            var q = from a in xs where a > 1 select a into b select b;\n            label: F();\n            while (true) F();\n            var t = $\"{xs.Select(z => z + 1)}\";\n        }\n    }\n}\n";
        let expected = [
            "13 789 1 4 -1",
            "28 49 1 4 18",
            "50 787 1 4 -1",
            "66 77 1 4 -1",
            "123 781 1 4 -1",
            "148 154 0 2 144",
            "192 206 0 2 176",
            "194 205 1 4 -1",
            "194 206 0 2 193",
            "231 241 0 2 228",
            "233 240 1 4 -1",
            "272 278 0 2 263",
            "274 277 1 4 -1",
            "274 278 0 2 273",
            "308 318 0 2 300",
            "310 317 1 4 -1",
            "341 348 0 2 340",
            "343 347 1 4 -1",
            "378 433 0 2 370",
            "380 432 1 4 -1",
            "380 433 0 2 379",
            "382 386 1 4 -1",
            "409 417 1 4 -1",
            "409 419 0 2 408",
            "460 470 0 18 451",
            "462 468 1 4 -1",
            "462 470 0 2 461",
            "485 496 1 4 -1",
            "500 501 1 4 -1",
            "527 598 1 4 -1",
            "535 543 1 4 -1",
            "554 568 0 18 543",
            "556 567 1 4 -1",
            "556 568 0 2 555",
            "569 582 1 4 -1",
            "590 598 1 4 -1",
            "629 633 1 4 620",
            "632 669 0 4 620",
            "683 689 -1 4 -1",
            "720 725 1 4 -1",
            "762 768 0 2 -2",
        ];
        assert_eq!(dump(source), expected);
    }

    #[test]
    fn the_tree_search_can_miss_the_smallest_interval() {
        // Six identical members (as checked with `dotnet format`): the smallest interval
        // around each comment is the `from` clause's, but Roslyn's search returns the
        // larger alignment interval of the query for members 1, 3, 5 and 6.
        let member = |n: usize| {
            format!(
                "    public virtual Task G{n}(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                      // g{n}\n                  where o.OrderID == 10643\n                  select o);\n"
            )
        };
        let members: Vec<String> = (1..=6).map(member).collect();
        let source = format!("public class T\n{{\n{}}}\n", members.join("\n"));
        let options = FormatOptions::default();
        let comments: Vec<usize> = source.match_indices("// g").map(|(i, _)| i).collect();
        let found: Vec<&str> = debug_containing_spans(&source, &options, &comments)
            .into_iter()
            .map(|span| {
                let (start, end) = span.unwrap();
                if source[start..end].trim_start().starts_with("// g") {
                    "query"
                } else {
                    "from clause"
                }
            })
            .collect();
        assert_eq!(
            found,
            [
                "query",
                "from clause",
                "query",
                "from clause",
                "query",
                "query"
            ]
        );
    }
}
